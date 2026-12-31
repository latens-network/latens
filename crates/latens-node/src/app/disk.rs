//! Quali copie dei file scaricati si possono cancellare dallo store (vedi [`crate::space`]).

use std::{collections::HashSet, path::Path};

use iroh_blobs::{format::collection::Collection, Hash};
use latens::catalog::ContentKind;

use super::{App, DlKind, DlState};
use crate::{
    content::safe_relative,
    data::{allowed_hashes, padding_hash},
    space,
};

impl App {
    /// Contenuti che serviamo: file condivisi, blocchi del catalogo, cartelle con i loro file.
    async fn served(&self) -> HashSet<Hash> {
        let roots: Vec<(Hash, ContentKind)> = self
            .provided
            .lock()
            .unwrap()
            .iter()
            .map(|(h, p)| (*h, p.announced.clone().unwrap_or(ContentKind::File)))
            .chain(self.finished.serving())
            .collect();
        // Il blocco di riempimento serve a ogni fornitore.
        let mut set = HashSet::from([padding_hash()]);
        for (h, kind) in roots {
            set.extend(allowed_hashes(&self.store, h, kind).await);
        }
        set
    }

    /// Contenuti dei download in lista che soddisfano `which`.
    async fn of_downloads(&self, which: impl Fn(&super::Download) -> bool) -> HashSet<Hash> {
        let roots: Vec<(Hash, ContentKind)> = self
            .downloads
            .lock()
            .unwrap()
            .iter()
            .filter(|d| which(d))
            .map(|d| (d.hash, d.kind.content()))
            .collect();
        let mut set = HashSet::new();
        for (h, kind) in roots {
            set.extend(allowed_hashes(&self.store, h, kind).await);
        }
        set
    }

    /// Un contenuto di questo download si può spostare fuori dallo store? No se lo serviamo già da
    /// un'altra parte, o se serve a un altro download.
    pub(super) async fn used_elsewhere(&self, hash: Hash) -> HashSet<Hash> {
        let mut set = self.served().await;
        set.extend(self.of_downloads(|d| d.hash != hash).await);
        set
    }

    /// Il download è stato tolto dalla lista: le sue copie nello store non servono più.
    pub(super) async fn free_download(&self, hash: Hash, kind: ContentKind) {
        let mut mine = allowed_hashes(&self.store, hash, kind).await;
        let used = self.used_elsewhere(hash).await;
        mine.retain(|h| !used.contains(h));
        self.space.free(mine);
    }

    /// Una volta all'avvio, dopo la prima scansione delle condivisioni: libera le copie lasciate
    /// dalle versioni precedenti. Quelle dei download completati, se il file dell'utente c'è ed è
    /// intero, e quelle dei download che non sono più in lista.
    /// `only`: quelle già chieste la volta prima. Restituisce quelle chieste adesso.
    pub(super) async fn reclaim_space(&self, only: Option<HashSet<Hash>>) -> HashSet<Hash> {
        let owned = space::owned(&self.data_dir.join("blobs"));
        if owned.is_empty() {
            return HashSet::new();
        }
        let mut keep = self.served().await;
        let missing = self.incomplete_exports().await;
        keep.extend(
            self.of_downloads(|d| {
                d.state != DlState::Completato || d.keep || missing.contains(&d.hash)
            })
            .await,
        );
        let free: Vec<(Hash, u64)> = owned
            .into_iter()
            .filter(|(h, _)| !keep.contains(h) && only.as_ref().is_none_or(|o| o.contains(h)))
            .collect();
        if !free.is_empty() {
            let bytes: u64 = free.iter().map(|(_, n)| n).sum();
            println!(
                "{}",
                crate::tr!("cli.app.space_freed", free.len(), bytes >> 20)
            );
            for (h, _) in &free {
                if !space::remove_unknown(&self.store, &self.data_dir.join("blobs"), *h).await {
                    self.space.free([*h]);
                }
            }
        }
        free.into_iter().map(|(h, _)| h).collect()
    }

    /// Download completati il cui file manca o è cambiato: la copia nello store è l'unica buona.
    async fn incomplete_exports(&self) -> HashSet<Hash> {
        let done: Vec<_> = self
            .downloads
            .lock()
            .unwrap()
            .iter()
            .filter(|d| d.state == DlState::Completato)
            .map(|d| (d.hash, d.kind.clone(), d.path.clone()))
            .collect();
        let mut out = HashSet::new();
        for (hash, kind, path) in done {
            let ok = match (&path, &kind) {
                (None, _) => false,
                (Some(p), DlKind::File) => self.same_size(hash, p).await,
                // La copia nello store è cifrata: basta che il file aperto ci sia.
                (Some(p), DlKind::Private(_)) => p.is_file(),
                (Some(p), DlKind::Folder) => match Collection::load(hash, &self.store).await {
                    Ok(c) => {
                        let mut all = true;
                        for (rel, h) in c.iter() {
                            all = all && self.same_size(*h, &p.join(safe_relative(rel))).await;
                        }
                        all
                    }
                    Err(_) => false,
                },
            };
            if !ok {
                out.insert(hash);
            }
        }
        out
    }

    async fn same_size(&self, hash: Hash, path: &Path) -> bool {
        use iroh_blobs::api::blobs::BlobStatus;
        let Ok(meta) = std::fs::metadata(path) else {
            return false;
        };
        match self.store.blobs().status(hash).await {
            Ok(BlobStatus::Complete { size }) => meta.is_file() && meta.len() == size,
            // Lo store non lo conosce: la sua copia, se c'è, non serve a nessuno.
            Ok(BlobStatus::NotFound) => meta.is_file(),
            _ => false,
        }
    }
}
