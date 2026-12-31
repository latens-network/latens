//! Chi scarica fornisce anche: i pezzi già arrivati di un download si offrono a chi sta
//! scaricando la stessa cosa. Niente entra nel catalogo: del file finito si occupa `finished`.
//!
//! È una funzione che cambia cosa Latens fa per conto dell'utente: resta spenta finché lui non
//! la accetta dal riquadro delle novità o dalle impostazioni ([`App::news`]).

use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};

use anyhow::Result;
use iroh_blobs::Hash;
use latens::catalog::ContentKind;
use tokio::task::AbortHandle;

use super::{App, DlKind, DlState};
use crate::{
    config::Config,
    session::{Progress, Provider},
};

/// Ogni quanto si guarda quali download offrire.
const TICK: Duration = Duration::from_secs(5);

/// Versioni con novità da accettare, dalla più recente: i testi sono `gui.news.<versione>.*`.
const NEWS: &[(&str, fn(&Config) -> bool)] = &[
    ("0.5.5", |c| c.share_finished.is_none()),
    ("0.5.0", |c| c.share_downloads.is_none()),
];

/// Un download i cui pezzi vengono offerti adesso.
pub(super) struct Offered {
    task: AbortHandle,
    progress: Arc<Progress>,
    kind: ContentKind,
}

impl App {
    /// Versioni le cui novità aspettano una scelta: fino ad allora restano spente.
    pub fn news(&self) -> Vec<&'static str> {
        let c = self.config.lock().unwrap();
        NEWS.iter()
            .filter(|(_, pending)| pending(&c))
            .map(|(v, _)| *v)
            .collect()
    }

    /// "Accetta tutto": le novità ancora da scegliere prendono il valore predefinito.
    pub fn accept_news(&self) -> Result<()> {
        let mut c = self.config.lock().unwrap();
        c.share_downloads.get_or_insert(true);
        c.share_finished.get_or_insert(true);
        c.save(&self.data_dir)
    }

    /// Dove si ricordano le dimensioni vere dei file di un download.
    pub(super) fn layout_path(&self, hash: Hash) -> PathBuf {
        self.data_dir
            .join("pezzi")
            .join(format!("{}.json", hash.to_hex()))
    }

    pub(super) async fn partials_loop(self: Arc<Self>) {
        let mut offered: HashMap<Hash, Offered> = HashMap::new();
        loop {
            self.offer_partials(&mut offered);
            tokio::time::sleep(TICK).await;
        }
    }

    /// Comincia a offrire i download in corso, smette con quelli finiti, tolti o vietati.
    /// I trasferimenti già aperti finiscono comunque.
    fn offer_partials(&self, offered: &mut HashMap<Hash, Offered>) {
        let Some(control) = self.control.get() else {
            return;
        };
        let on = self.config.lock().unwrap().share_downloads == Some(true);
        let mut wanted: HashMap<Hash, (Arc<Progress>, ContentKind)> = HashMap::new();
        if on {
            for d in self.downloads.lock().unwrap().iter() {
                let running = matches!(d.state, DlState::Cerca | DlState::Scarica | DlState::Fonti);
                if running && d.share && !matches!(d.kind, DlKind::Private(_)) {
                    wanted.insert(d.hash, (d.progress.clone(), d.kind.content()));
                }
            }
        }
        wanted.retain(|h, _| {
            !self.provided.lock().unwrap().contains_key(h)
                && self.blocked_reason(h.as_bytes()).is_none()
        });
        offered.retain(|h, o| {
            let keep = !o.task.is_finished()
                && wanted
                    .get(h)
                    .is_some_and(|(p, k)| Arc::ptr_eq(p, &o.progress) && *k == o.kind);
            if !keep {
                o.task.abort();
            }
            keep
        });
        for (hash, (progress, kind)) in wanted {
            offered.entry(hash).or_insert_with(|| {
                let provider = Arc::new(Provider {
                    kind: kind.clone(),
                    control: control.clone(),
                    store: self.store.clone(),
                    relays: self.relays.clone(),
                    hash,
                    // La dimensione la dà la mappa.
                    size: 0,
                    slots: self.slots.clone(),
                    table: true,
                    inbox: None,
                    partial: Some(progress.clone()),
                });
                Offered {
                    task: tokio::spawn(provider.serve()).abort_handle(),
                    progress,
                    kind,
                }
            });
        }
    }
}
