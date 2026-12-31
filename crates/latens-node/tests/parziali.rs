#![recursion_limit = "256"]
//! File parziali: chi sta scaricando fornisce anche. Con un relay vero su 127.0.0.1.

use std::{collections::HashSet, path::PathBuf, sync::Arc, time::Duration};

use iroh_blobs::{store::mem::MemStore, Hash};
use latens::catalog::ContentKind;
use latens_node::{
    control::{Control, MemControl},
    credits::UploadSlots,
    data::{self, RelayLimits},
    relays::{self, RelayBook},
    session::{fetch, FetchOptions, FetchReport, Progress, Provider},
};
use tokio::task::JoinHandle;

const PIECE: u64 = 4 << 20;
const PIECES: u64 = 12;

struct Net {
    control: Control,
    url: String,
    _relay: Box<dyn std::any::Any + Send + Sync>,
    dir: tempfile::TempDir,
}

struct Peer {
    store: MemStore,
    progress: Arc<Progress>,
    layout: PathBuf,
}

async fn net() -> Net {
    net_with(RelayLimits::default()).await
}

async fn net_with(limits: RelayLimits) -> Net {
    relays::allow_loopback_relays_for_simulation();
    let (relay, url) = data::spawn_relay(([127, 0, 0, 1], 0).into(), vec![], limits)
        .await
        .unwrap();
    Net {
        control: Control::Mem(MemControl::default()),
        url: latens::directory::canonical(url.as_str()),
        _relay: Box::new(relay),
        dir: tempfile::tempdir().unwrap(),
    }
}

fn content() -> (Vec<u8>, u64) {
    let size = PIECES * PIECE - 1000;
    let mut b = vec![0u8; size as usize];
    getrandom::fill(&mut b).unwrap();
    (b, size)
}

impl Net {
    fn book(&self) -> Arc<RelayBook> {
        RelayBook::new(vec![self.url.clone()])
    }

    fn peer(&self, name: &str) -> Peer {
        Peer {
            store: MemStore::new(),
            progress: Arc::default(),
            layout: self.dir.path().join(name),
        }
    }

    fn serve(
        &self,
        store: &MemStore,
        hash: Hash,
        size: u64,
        kind: ContentKind,
        partial: Option<Arc<Progress>>,
    ) -> JoinHandle<()> {
        let table_only = partial.is_some();
        let p = Arc::new(Provider {
            kind,
            control: self.control.clone(),
            store: (**store).clone(),
            relays: self.book(),
            hash,
            size,
            slots: UploadSlots::new(8),
            table: true,
            inbox: (!table_only).then_some(latens_node::control::MAIN_INBOX),
            partial,
        });
        tokio::spawn(async move {
            let _ = p.serve().await;
        })
    }

    async fn fetch(
        &self,
        p: &Peer,
        hash: Hash,
        kind: ContentKind,
        partial: bool,
        ranges: Option<Vec<(u64, u64)>>,
    ) -> anyhow::Result<FetchReport> {
        let opts = FetchOptions {
            max_sources: 4,
            max_rounds: 2,
            max_size: None,
            expected_size: None,
            admit: None,
            wallet: None,
            min_relays_to_spend: usize::MAX,
            hide_sizes: false,
            small_pad: false,
            ranges,
            direct: Vec::new(),
            direct_only: false,
            partial,
            layout: Some(p.layout.clone()),
        };
        fetch(
            &self.control,
            &p.store,
            &self.book(),
            hash,
            kind,
            &opts,
            Some(p.progress.clone()),
        )
        .await
    }

    /// Dà a `p` solo questi pezzi, come se il suo download si fosse fermato lì.
    async fn give(&self, p: &Peer, hash: Hash, size: u64, pieces: impl Iterator<Item = u64>) {
        let r = pieces
            .map(|i| (i * PIECE, ((i + 1) * PIECE).min(size)))
            .collect();
        self.fetch(p, hash, ContentKind::File, false, Some(r))
            .await
            .unwrap();
        std::fs::write(
            &p.layout,
            serde_json::to_vec(&vec![(hash.to_hex().to_string(), size)]).unwrap(),
        )
        .unwrap();
    }
}

async fn whole(p: &Peer, hash: Hash) -> Vec<u8> {
    p.store.blobs().get_bytes(hash).await.unwrap().to_vec()
}

/// La fonte completa è sparita: due metà che non bastano da sole si completano a vicenda, e un
/// terzo che parte da zero finisce anche lui.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn senza_fonte_completa_ci_si_completa_a_vicenda() {
    let n = net().await;
    let (bytes, size) = content();
    let src = MemStore::new();
    let hash = src.add_bytes(bytes.clone()).await.unwrap().hash;
    let source = n.serve(&src, hash, size, ContentKind::File, None);
    let (a, b, c) = (n.peer("a"), n.peer("b"), n.peer("c"));
    n.give(&a, hash, size, (0..PIECES).filter(|i| i % 2 == 0))
        .await;
    n.give(&b, hash, size, (0..PIECES).filter(|i| i % 2 == 1))
        .await;
    source.abort();
    tokio::time::sleep(Duration::from_millis(500)).await;

    let kind = ContentKind::File;
    let _s: Vec<_> = [&a, &b, &c]
        .iter()
        .map(|p| n.serve(&p.store, hash, size, kind.clone(), Some(p.progress.clone())))
        .collect();
    let all = async {
        tokio::join!(
            n.fetch(&a, hash, kind.clone(), true, None),
            n.fetch(&b, hash, kind.clone(), true, None),
            n.fetch(&c, hash, kind.clone(), true, None),
        )
    };
    let (ra, rb, rc) = tokio::time::timeout(Duration::from_secs(240), all)
        .await
        .expect("non finisce");
    ra.unwrap();
    rb.unwrap();
    rc.unwrap();
    for p in [&a, &b, &c] {
        assert!(whole(p, hash).await == bytes);
    }
}

/// Chi non ha detto sì non riceve da chi ha solo una parte: tutto come prima.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chi_non_accetta_resta_come_prima() {
    let n = net().await;
    let (bytes, size) = content();
    let src = MemStore::new();
    let hash = src.add_bytes(bytes).await.unwrap().hash;
    let source = n.serve(&src, hash, size, ContentKind::File, None);
    let (a, b) = (n.peer("a"), n.peer("b"));
    n.give(&a, hash, size, 1..PIECES).await;
    source.abort();
    let kind = ContentKind::File;
    // `a` offre quello che ha; la sua coda nasce dalle dimensioni ricordate.
    let _s = n.serve(&a.store, hash, size, kind.clone(), Some(a.progress.clone()));
    let _ = tokio::time::timeout(
        Duration::from_secs(8),
        n.fetch(&a, hash, kind.clone(), true, None),
    )
    .await;
    assert!(a.progress.map().is_some());
    let _ = tokio::time::timeout(
        Duration::from_secs(25),
        n.fetch(&b, hash, kind, false, None),
    )
    .await;
    assert_eq!(
        b.progress.bytes.load(std::sync::atomic::Ordering::Relaxed),
        0
    );
}

/// Chi dice di avere pezzi che non ha non blocca il download: si finisce dalla fonte vera.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn una_mappa_falsa_non_blocca() {
    let n = net().await;
    let (bytes, size) = content();
    let src = MemStore::new();
    let hash = src.add_bytes(bytes.clone()).await.unwrap().hash;
    let kind = ContentKind::File;
    let source = n.serve(&src, hash, size, kind.clone(), None);
    let honest = n.peer("honest");
    n.fetch(&honest, hash, kind.clone(), false, None)
        .await
        .unwrap();
    // La mappa è di chi ha tutto, ma dietro non c'è niente.
    let empty = MemStore::new();
    let _liar = n.serve(
        &empty,
        hash,
        size,
        kind.clone(),
        Some(honest.progress.clone()),
    );
    let v = n.peer("v");
    n.give(&v, hash, size, 0..2).await;
    let rep = tokio::time::timeout(
        Duration::from_secs(180),
        n.fetch(&v, hash, kind, true, None),
    )
    .await
    .expect("bloccato")
    .unwrap();
    assert!(rep
        .sources
        .iter()
        .filter(|s| s.partial)
        .all(|s| s.bytes == 0));
    assert!(whole(&v, hash).await == bytes);
    source.abort();
}

/// Gli aggiornamenti della mappa possono perdersi (il percorso anonimo passava da un nodo spento):
/// chi scarica prova lo stesso, e non resta fermo accanto a chi ha già tutto.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn una_mappa_rimasta_indietro_non_blocca() {
    let n = net().await;
    let (bytes, size) = content();
    let src = MemStore::new();
    let hash = src.add_bytes(bytes.clone()).await.unwrap().hash;
    let kind = ContentKind::File;
    let source = n.serve(&src, hash, size, kind.clone(), None);
    let a = n.peer("a");
    n.give(&a, hash, size, PIECES / 2..PIECES).await;
    source.abort();
    let _ = tokio::time::timeout(
        Duration::from_secs(3),
        n.fetch(&a, hash, kind.clone(), true, None),
    )
    .await;
    assert!(a.progress.map().is_some());
    // La mappa è ferma a metà file, ma i pezzi ci sono tutti.
    let _stale = n.serve(&src, hash, size, kind.clone(), Some(a.progress.clone()));
    let v = n.peer("v");
    tokio::time::timeout(Duration::from_secs(60), n.fetch(&v, hash, kind, true, None))
        .await
        .expect("bloccato")
        .unwrap();
    assert!(whole(&v, hash).await == bytes);
}

/// Una cartella: i pezzi hanno lo stesso numero per tutti, qualunque file sia già completo.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cartella_tra_chi_scarica() {
    let n = net().await;
    let src = MemStore::new();
    let mut files = Vec::new();
    for (i, len) in [9 << 20, 100, 5 << 20, 0, 6 << 20].into_iter().enumerate() {
        let mut b = vec![0u8; len];
        getrandom::fill(&mut b).unwrap();
        let h = src.add_bytes(b).await.unwrap().hash;
        files.push((format!("f{i}"), h));
    }
    let col: iroh_blobs::format::collection::Collection = files.clone().into_iter().collect();
    let root = col.store(&src).await.unwrap();
    let hash = root.hash();
    let kind = ContentKind::Folder;
    let size = 20 << 20;
    let _source = n.serve(&src, hash, size, kind.clone(), None);
    let a = n.peer("a");
    // `a` ha già un file intero in mezzo.
    a.store
        .add_bytes(src.blobs().get_bytes(files[2].1).await.unwrap())
        .await
        .unwrap();
    let b = n.peer("b");
    let _sa = n.serve(&a.store, hash, size, kind.clone(), Some(a.progress.clone()));
    let _sb = n.serve(&b.store, hash, size, kind.clone(), Some(b.progress.clone()));
    let (ra, rb) = tokio::join!(
        n.fetch(&a, hash, kind.clone(), true, None),
        n.fetch(&b, hash, kind.clone(), true, None)
    );
    ra.unwrap();
    rb.unwrap();
    assert_eq!(a.progress.map(), b.progress.map());
    let unique: HashSet<_> = files.iter().map(|f| f.1).collect();
    for h in unique {
        let want = src.blobs().get_bytes(h).await.unwrap();
        assert!(a.store.blobs().get_bytes(h).await.unwrap() == want);
        assert!(b.store.blobs().get_bytes(h).await.unwrap() == want);
    }
}

/// Misura (non una prova): una fonte con un solo posto e sei che scaricano insieme, con e senza lo
/// scambio. `cargo test --release --test parziali -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore]
async fn misura_una_fonte_lenta() {
    for partial in [false, true] {
        let n = Arc::new(
            net_with(RelayLimits {
                per_client: Some(6 << 20),
                ..RelayLimits::default()
            })
            .await,
        );
        let (bytes, size) = content();
        let src = MemStore::new();
        let hash = src.add_bytes(bytes).await.unwrap().hash;
        let kind = ContentKind::File;
        let p = Arc::new(Provider {
            kind: kind.clone(),
            control: n.control.clone(),
            store: (*src).clone(),
            relays: n.book(),
            hash,
            size,
            slots: UploadSlots::new(1),
            table: true,
            inbox: Some(latens_node::control::MAIN_INBOX),
            partial: None,
        });
        let _source = tokio::spawn(p.serve());
        let t = std::time::Instant::now();
        let mut all = tokio::task::JoinSet::new();
        for i in 0..6 {
            let (n, kind) = (n.clone(), kind.clone());
            all.spawn(async move {
                let p = n.peer(&format!("p{partial}{i}"));
                let _s = partial
                    .then(|| n.serve(&p.store, hash, size, kind.clone(), Some(p.progress.clone())));
                let r = n.fetch(&p, hash, kind, partial, None).await;
                let from_partials = r.as_ref().map(|r| {
                    r.sources
                        .iter()
                        .filter(|s| s.partial)
                        .map(|s| s.bytes)
                        .sum::<u64>()
                });
                (t.elapsed(), from_partials.map_err(|e| format!("{e:#}")))
            });
        }
        while let Some(r) = all.join_next().await {
            let (at, got) = r.unwrap();
            eprintln!("scambio={partial} finito a {at:.1?}, da parziali {got:?}");
        }
    }
}
