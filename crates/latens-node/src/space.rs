//! Spazio dello store: cancella le copie dei file scaricati che non servono più.
//!
//! Lo store non offre un modo per cancellare un contenuto preciso, solo una pulizia periodica che
//! toglie tutto ciò che nessuno protegge. Qui la si usa al contrario: si protegge tutto tranne gli
//! hash chiesti con [`Space::free`]. Senza richieste la pulizia non parte nemmeno.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use anyhow::Result;
use iroh_blobs::{
    api::{
        blobs::{BlobStatus, ExportMode, ExportOptions},
        Store,
    },
    store::{
        fs::{options::Options, FsStore},
        GcConfig, ProtectOutcome,
    },
    Hash,
};

/// Ogni quanto si guarda se c'è qualcosa da cancellare.
const EVERY: Duration = Duration::from_secs(30);
/// Sotto questa dimensione una copia senza padrone si lascia stare: può essere un blocco del
/// catalogo o una lista, e non pesa.
const MIN_ORPHAN: u64 = 1 << 20;

#[derive(Default)]
pub struct Space {
    store: OnceLock<Store>,
    /// Da cancellare al prossimo giro.
    pending: Mutex<HashSet<Hash>>,
    /// In cancellazione in questo giro.
    sweeping: Mutex<HashSet<Hash>>,
}

impl Space {
    /// Apre lo store dell'app con la pulizia a richiesta.
    pub async fn open(dir: &Path) -> Result<(FsStore, Arc<Self>)> {
        Self::open_every(dir, EVERY).await
    }

    async fn open_every(dir: &Path, interval: Duration) -> Result<(FsStore, Arc<Self>)> {
        let space = Arc::new(Self::default());
        let me = space.clone();
        let mut options = Options::new(dir);
        options.gc = Some(GcConfig {
            interval,
            add_protected: Some(Arc::new(move |live: &mut HashSet<Hash>| {
                let me = me.clone();
                Box::pin(async move { me.protect(live).await })
            })),
        });
        let fs = FsStore::load_with_opts(dir.join("blobs.db"), options).await?;
        let _ = space.store.set((*fs).clone());
        Ok((fs, space))
    }

    async fn protect(self: Arc<Self>, live: &mut HashSet<Hash>) -> ProtectOutcome {
        let targets = std::mem::take(&mut *self.pending.lock().unwrap());
        *self.sweeping.lock().unwrap() = targets.clone();
        let Some(store) = self.store.get().cloned().filter(|_| !targets.is_empty()) else {
            return ProtectOutcome::Abort;
        };
        // In un compito a parte: il flusso dello store non si può aspettare da qui.
        let all = tokio::spawn(async move {
            let all = store.blobs().list().hashes().await?;
            anyhow::Ok(all.into_iter().collect::<HashSet<_>>())
        })
        .await;
        let Ok(Ok(all)) = all else {
            // Nel dubbio non si cancella niente.
            return ProtectOutcome::Abort;
        };
        live.extend(all);
        live.retain(|h| !targets.contains(h));
        ProtectOutcome::Continue
    }

    /// Cancella questi contenuti dallo store, entro circa un minuto. I file fuori dallo store (nelle
    /// cartelle dell'utente) non si toccano mai.
    pub fn free(&self, hashes: impl IntoIterator<Item = Hash>) {
        self.pending.lock().unwrap().extend(hashes);
    }

    /// Aspetta che una cancellazione già chiesta sia finita.
    pub async fn settled(&self, hash: Hash) {
        let Some(store) = self.store.get() else {
            return;
        };
        loop {
            if !self.pending.lock().unwrap().contains(&hash) {
                let gone = !self.sweeping.lock().unwrap().contains(&hash)
                    || matches!(store.blobs().status(hash).await, Ok(BlobStatus::NotFound));
                if gone {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
}

/// Scrive un contenuto dello store in `out`. Se nessun altro lo usa lo **sposta**: lo store da lì in
/// poi legge il file dell'utente, e lo spazio occupato è uno solo.
pub async fn export(store: &Store, hash: Hash, out: &Path, copy: bool) -> Result<()> {
    if !copy {
        let moved = store
            .blobs()
            .export_with_opts(ExportOptions {
                hash,
                mode: ExportMode::TryReference,
                target: out.to_path_buf(),
            })
            .await;
        if moved.is_ok() {
            return Ok(());
        }
    }
    // Disco che non permette lo spostamento, o contenuto usato anche da altri.
    store.blobs().export(hash, out).await?;
    Ok(())
}

/// Copie intere o parziali tenute dentro lo store, con la loro dimensione. Quelle che lo store legge
/// dalle cartelle dell'utente non ci sono.
pub fn owned(blobs_dir: &Path) -> Vec<(Hash, u64)> {
    let Ok(dir) = std::fs::read_dir(blobs_dir.join("data")) else {
        return Vec::new();
    };
    dir.flatten()
        .filter_map(|e| {
            let path = PathBuf::from(e.file_name());
            let data = path.extension().is_some_and(|x| x == "data");
            let hash = path.file_stem()?.to_str()?.parse().ok()?;
            let len = e.metadata().ok()?.len();
            (data && len >= MIN_ORPHAN).then_some((hash, len))
        })
        .collect()
}

/// Cancella i file di un contenuto che lo store non conosce: restano quando il programma viene
/// interrotto prima che lo store registri un contenuto appena finito. Nessuno li può più usare, e la
/// pulizia dello store non li vede.
pub async fn remove_unknown(store: &Store, blobs_dir: &Path, hash: Hash) -> bool {
    let unknown = matches!(store.blobs().status(hash).await, Ok(BlobStatus::NotFound));
    if unknown {
        for ext in ["data", "obao4", "sizes4", "bitfield"] {
            let name = format!("{}.{ext}", hash.to_hex());
            let _ = std::fs::remove_file(blobs_dir.join("data").join(name));
        }
    }
    unknown
}

/// Lunghezza della copia nello store; `None` se lo store non la conosce. Un contenuto interrotto
/// appena finito può risultare ancora parziale: allora vale la lunghezza del suo file.
pub async fn stored_len(store: &Store, blobs_dir: &Path, hash: Hash) -> Option<u64> {
    match store.blobs().status(hash).await {
        Ok(BlobStatus::Complete { size }) => Some(size),
        Ok(BlobStatus::Partial { .. }) => {
            let file = blobs_dir
                .join("data")
                .join(format!("{}.data", hash.to_hex()));
            Some(std::fs::metadata(file).map_or(0, |m| m.len()))
        }
        // Nel dubbio la lunghezza non torna, e la copia resta.
        Err(_) => Some(u64::MAX),
        Ok(BlobStatus::NotFound) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn gone(store: &Store, h: Hash) -> bool {
        matches!(store.blobs().status(h).await, Ok(BlobStatus::NotFound))
    }

    #[tokio::test]
    async fn si_sposta_e_si_cancella_solo_quello_chiesto() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("blobs");
        let (fs, space) = Space::open_every(&dir, Duration::from_millis(200))
            .await
            .unwrap();
        let big = |n: u8| vec![n; 3 << 20];
        let a = fs
            .blobs()
            .add_bytes(big(1))
            .temp_tag()
            .await
            .unwrap()
            .hash();
        let b = fs
            .blobs()
            .add_bytes(big(2))
            .temp_tag()
            .await
            .unwrap()
            .hash();
        let c = fs
            .blobs()
            .add_bytes(big(3))
            .temp_tag()
            .await
            .unwrap()
            .hash();
        fs.sync_db().await.unwrap();
        assert_eq!(owned(&dir).len(), 3);

        // Spostato: il file c'è, lo store lo legge ancora, la copia interna no.
        let out = tmp.path().join("scaricati").join("a.bin");
        export(&fs, a, &out, false).await.unwrap();
        fs.sync_db().await.unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), big(1));
        assert_eq!(fs.blobs().get_bytes(a).await.unwrap().to_vec(), big(1));
        assert!(owned(&dir).iter().all(|(h, _)| *h != a));

        // Copiato: ci sono tutti e due.
        let out_b = tmp.path().join("scaricati").join("b.bin");
        export(&fs, b, &out_b, true).await.unwrap();
        assert!(owned(&dir).iter().any(|(h, _)| *h == b));

        // Senza richieste non sparisce niente, nemmeno se nessuno lo protegge.
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!gone(&fs, b).await && !gone(&fs, c).await);

        // Cancellati i due chiesti; il file dell'utente resta, e il terzo contenuto pure.
        space.free([a, b]);
        tokio::time::timeout(Duration::from_secs(20), async {
            space.settled(a).await;
            space.settled(b).await;
        })
        .await
        .unwrap();
        assert!(gone(&fs, a).await && gone(&fs, b).await && !gone(&fs, c).await);
        assert_eq!(std::fs::read(&out).unwrap(), big(1));
        let left: Vec<Hash> = owned(&dir).into_iter().map(|(h, _)| h).collect();
        assert_eq!(left, vec![c]);

        // Un file che lo store non conosce si toglie a mano; uno che conosce non si tocca.
        let lost = Hash::new(b"mai registrato");
        let file = |h: Hash| dir.join("data").join(format!("{}.data", h.to_hex()));
        std::fs::write(file(lost), big(4)).unwrap();
        assert_eq!(owned(&dir).len(), 2);
        assert!(remove_unknown(&fs, &dir, lost).await && !file(lost).exists());
        assert!(!remove_unknown(&fs, &dir, c).await && file(c).exists());
    }

    /// Interrotto appena finito, dopo una ripresa: lo store lo crede ancora parziale.
    #[tokio::test]
    async fn anche_una_copia_creduta_parziale_si_misura_e_si_cancella() {
        use iroh_blobs::protocol::{ChunkRanges, ChunkRangesExt};
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("blobs");
        let (fs, space) = Space::open_every(&dir, Duration::from_millis(200))
            .await
            .unwrap();
        let len = 8u64 << 20;
        let mem = iroh_blobs::store::mem::MemStore::new();
        let h = mem.add_bytes(vec![7u8; len as usize]).await.unwrap().hash;
        let end = ChunkRanges::bytes(len / 2..len);
        let bao = mem.export_bao(h, end.clone()).bao_to_vec().await.unwrap();
        fs.import_bao_bytes(h, end, bao).await.unwrap();
        fs.sync_db().await.unwrap();
        let status = fs.blobs().status(h).await.unwrap();
        assert!(matches!(status, BlobStatus::Partial { .. }));
        assert_eq!(stored_len(&fs, &dir, h).await, Some(len));
        assert_eq!(stored_len(&fs, &dir, Hash::new(b"altro")).await, None);
        space.free([h]);
        tokio::time::timeout(Duration::from_secs(20), space.settled(h))
            .await
            .unwrap();
        fs.sync_db().await.unwrap();
        assert_eq!(std::fs::read_dir(dir.join("data")).unwrap().count(), 0);
    }

    /// Chi sta prendendo pezzi da noi non si interrompe quando il file si sposta (su Windows un file
    /// aperto non sempre si lascia rinominare).
    #[tokio::test]
    async fn si_sposta_mentre_qualcuno_legge() {
        use tokio::io::AsyncReadExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("blobs");
        let (fs, _space) = Space::open(&dir).await.unwrap();
        let data: Vec<u8> = (0..8u32 << 20).map(|i| (i % 251) as u8).collect();
        let h = fs
            .blobs()
            .add_bytes(data.clone())
            .temp_tag()
            .await
            .unwrap()
            .hash();
        fs.sync_db().await.unwrap();
        let mut reader = fs.blobs().reader(h);
        let mut got = vec![0; 1 << 20];
        reader.read_exact(&mut got).await.unwrap();
        let out = tmp.path().join("scaricati").join("a.bin");
        export(&fs, h, &out, false).await.unwrap();
        reader.read_to_end(&mut got).await.unwrap();
        assert!(got == data);
        assert!(std::fs::read(&out).unwrap() == data);
        fs.sync_db().await.unwrap();
        assert!(owned(&dir).is_empty(), "spostato, non copiato");
        // E si legge ancora da capo, dal file dell'utente.
        assert!(fs.blobs().get_bytes(h).await.unwrap() == data);
    }
}
