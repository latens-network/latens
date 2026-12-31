//! SOLO PER LA MISURA (ramo banco/pseudonimi, non va in `prossima`): pseudonimi in più, ognuno con
//! il suo registro, la sua testa a ogni slot e la sua casella postale, come quelli dei download.
use std::{sync::Arc, time::Duration};

use anyhow::Result;
use iroh_blobs::Hash;
use latens::catalog::ContentKind;

use super::{now_secs, App};
use crate::{
    catalog::Identity,
    feed::{build_blocks, Op},
    heads::{self, Head},
    inbox::Inbox,
    presence,
};

/// File in ogni registro: circa un mese di download, uno al giorno.
const FILES: u64 = 30;

fn entry(id: &Identity, k: u64) -> Op {
    let mut seed = id.public().to_vec();
    seed.extend(k.to_le_bytes());
    let h = *blake3::hash(&seed).as_bytes();
    Op::Add {
        hash: h,
        kind: 0,
        size: 1 << 30,
        name: format!("Release.di.prova.2026.1080p.WEB-DL.x264-{k}-GRUPPO.mkv"),
        sha256: Some(h),
        flags: 0,
        ext: Vec::new(),
    }
}

/// Pseudonimi di questo nodo: i loro registri non si copiano da sé stessi.
pub(super) static OWN: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashSet<latens::proto::Bytes32>>,
> = std::sync::LazyLock::new(Default::default);

impl App {
    pub(super) fn start_extra(self: &Arc<Self>) {
        let n: usize = crate::control::diag_env("LATENS_PSEUDONIMI")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        for k in 0..n {
            let me = self.clone();
            tokio::spawn(async move {
                if let Err(e) = me.extra(k).await {
                    eprintln!("[extra {k}] {e:#}");
                }
            });
        }
    }

    async fn extra(self: Arc<Self>, k: usize) -> Result<()> {
        let dir = self.data_dir.join(format!("extra{k}"));
        std::fs::create_dir_all(&dir)?;
        let id = Arc::new(Identity::load_or_create(&dir)?);
        OWN.lock().unwrap().insert(id.public());
        let i = id.clone();
        crate::relays::long_work(move || {
            i.pow();
        })
        .await;
        let inbox = Arc::new(Inbox::load_or_create(&dir)?);
        let control = loop {
            if let Some(c) = self.control.get() {
                break c.clone();
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        };
        let mut visible = self.visible.subscribe();
        tokio::spawn(inbox.clone().run(control.clone(), visible.clone()));
        visible.wait_for(|v| *v).await?;
        let key = super::random_key();
        let (mut seq, mut last, mut first) = (0u64, None, None);
        let (mut hint, mut wrote, mut count) = (None, 0u64, 0u64);
        loop {
            let now = now_secs();
            // Un download finito al giorno, solo sullo pseudonimo di questo mese.
            let mut r = [0u8; 4];
            getrandom::fill(&mut r).expect("generatore casuale");
            let fresh = k == 0 && u32::from_le_bytes(r) < u32::MAX / 1440;
            if seq == 0 || fresh {
                let ops = if seq == 0 {
                    count = FILES;
                    (0..FILES).map(|f| entry(&id, f)).collect()
                } else {
                    count += 1;
                    vec![entry(&id, count)]
                };
                let snap = seq == 0;
                for b in build_blocks(&id, seq + 1, last, presence::slot_start(now), snap, ops)? {
                    let bytes = b.encode();
                    let tag = self.store.add_bytes(bytes.clone()).await?;
                    self.provide_with(
                        Hash::from_bytes(b.hash()),
                        bytes.len() as u64,
                        String::new(),
                        ContentKind::File,
                        false,
                        false,
                        true,
                    );
                    std::mem::forget(tag);
                    if b.snapshot {
                        first = Some((b.seq, b.hash()));
                    }
                    (seq, last) = (b.seq, Some(b.hash()));
                }
                wrote = 0;
            }
            // Come per lo pseudonimo principale: se nell'ultima lettura la testa non c'era (casella
            // presa da un altro nello stesso momento), si riscrive.
            let lost = {
                let seen = self.online_publishers.lock().unwrap();
                !seen.is_empty() && !seen.contains(&id.public())
            };
            if lost && wrote > 0 && now.saturating_sub(wrote) > 660 {
                eprintln!("[extra {k}] testa sparita, si riscrive");
                wrote = 0;
            }
            let slot = presence::slot_start(now);
            if wrote == 0 || (wrote < slot && now >= presence::write_at(&key, slot)) {
                let head = Head::with_ext(
                    &id,
                    seq,
                    last,
                    first,
                    presence::head_time(now, None),
                    true,
                    vec![(heads::HEAD_EXT_INBOX, inbox.public().to_vec())],
                    crate::update::current(),
                );
                match heads::publish_head(&control, &head, hint, now).await {
                    Ok(h) => (hint, wrote) = (Some(h), now),
                    Err(e) => eprintln!("[extra {k}] testa: {e:#}"),
                }
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    }
}
