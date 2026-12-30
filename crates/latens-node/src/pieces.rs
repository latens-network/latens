//! I pezzi di un download: quali mancano, chi li ha, quale chiedere adesso.
//!
//! La numerazione è la stessa per tutti: i file nell'ordine dell'indice (senza doppioni), ognuno
//! diviso in blocchi da 4 MiB. Così due persone che scaricano la stessa cosa possono dirsi quali
//! pezzi hanno con un bit per pezzo ([`PieceMap`]).

use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

use anyhow::{ensure, Result};
use iroh_blobs::{
    api::Store,
    protocol::{ChunkRanges, GetRequest},
    Hash,
};

/// Dimensione di un pezzo: 4 MiB = 4096 chunk BLAKE3 da 1 KiB.
const PIECE_CHUNKS: u64 = 4096;
const CHUNK: u64 = 1024;
/// Pezzi oltre i quali non ci si scambiano mappe: devono stare in un messaggio della rete (24 KB,
/// cioè file fino a circa 800 GB).
pub const MAX_MAP_PIECES: usize = 24 * 1024 * 8;
/// Pezzi guardati al massimo per trovare il più raro.
const LOOK: usize = 4096;
/// Un pezzo chiesto da più di così, quando non ne restano altri, si chiede anche a una seconda fonte:
/// la prima può essersi spenta.
const SLOW: Duration = Duration::from_secs(15);

/// Un pezzo: un intervallo di chunk di un blob.
pub struct Piece {
    hash: Hash,
    start: u64,
    end: u64,
    /// Byte veri (l'ultimo pezzo di un file è più corto).
    pub bytes: u64,
}

/// Quali pezzi ha una fonte.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PieceMap {
    total: usize,
    bits: Vec<u8>,
}

impl PieceMap {
    pub fn new(total: usize) -> Self {
        Self {
            total,
            bits: vec![0; total.div_ceil(8)],
        }
    }
    /// Da un messaggio ricevuto: `None` se non può essere una mappa di `total` pezzi.
    pub fn from_wire(total: usize, bits: Vec<u8>) -> Option<Self> {
        (total > 0 && total <= MAX_MAP_PIECES && bits.len() == total.div_ceil(8))
            .then_some(Self { total, bits })
    }
    pub fn wire(&self) -> Vec<u8> {
        self.bits.clone()
    }
    pub fn total(&self) -> usize {
        self.total
    }
    pub fn has(&self, i: usize) -> bool {
        i < self.total && self.bits[i / 8] & (1 << (i % 8)) != 0
    }
    pub fn set(&mut self, i: usize, on: bool) {
        if i < self.total {
            let m = 1 << (i % 8);
            if on {
                self.bits[i / 8] |= m;
            } else {
                self.bits[i / 8] &= !m;
            }
        }
    }
    pub fn is_empty(&self) -> bool {
        self.bits.iter().all(|b| *b == 0)
    }
}

/// Mappa di una fonte collegata: cambia mentre anche lei scarica.
pub type SharedMap = Arc<Mutex<PieceMap>>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Todo,
    Inflight,
    Done,
}

/// Pezzi da scaricare, condivisi tra le connessioni verso i vari fornitori. Per un file
/// sono pezzi di un solo blob; per una cartella, i pezzi di tutti i suoi file.
pub struct Pieces {
    specs: Vec<Piece>,
    state: Vec<State>,
    todo: VecDeque<usize>,
    /// Pezzi chiesti e non ancora arrivati: da quando, e se li abbiamo già chiesti a due fonti.
    asked: HashMap<usize, (Instant, bool)>,
    pub done: usize,
    /// Pezzi già presenti in locale alla partenza.
    pub resumed: usize,
    /// Byte in tutto, e quelli già presenti in locale alla partenza.
    pub bytes_total: u64,
    pub bytes_have: u64,
    /// File di cui si conosce la dimensione vera, nell'ordine dei pezzi.
    layout: Vec<(Hash, u64)>,
    /// Mappe delle fonti parziali collegate adesso.
    peers: Vec<Weak<Mutex<PieceMap>>>,
}

impl Pieces {
    pub fn empty() -> Self {
        Self {
            specs: Vec::new(),
            state: Vec::new(),
            todo: VecDeque::new(),
            asked: HashMap::new(),
            done: 0,
            resumed: 0,
            bytes_total: 0,
            bytes_have: 0,
            layout: Vec::new(),
            peers: Vec::new(),
        }
    }

    /// Tutti i pezzi di questi file. Quelli già completi in locale contano come fatti.
    pub async fn from_layout(store: &Store, layout: &[(Hash, u64)]) -> Self {
        let mut p = Self::empty();
        for (hash, size) in layout {
            p.add_blob(store, *hash, *size).await;
        }
        p.shuffle();
        p
    }

    pub fn total(&self) -> usize {
        self.specs.len()
    }

    pub fn missing(&self) -> usize {
        self.total() - self.done
    }

    pub fn bytes_of(&self, p: usize) -> u64 {
        self.specs[p].bytes
    }

    pub fn request(&self, p: usize) -> GetRequest {
        let s = &self.specs[p];
        GetRequest::blob_ranges(
            s.hash,
            ChunkRanges::from(bao_tree::ChunkNum(s.start)..bao_tree::ChunkNum(s.end)),
        )
    }

    /// Il prossimo pezzo da chiedere a una fonte: tra quelli che ha (`None` = tutti), il più raro
    /// tra le fonti parziali collegate. Chi ha tutto dà così per primi i pezzi che nessun altro
    /// può dare. A parità decide l'ordine, che è casuale.
    pub fn take(&mut self, have: Option<&SharedMap>) -> Option<usize> {
        self.peers.retain(|w| w.strong_count() > 0);
        let peers: Vec<PieceMap> = self
            .peers
            .iter()
            .filter_map(|w| w.upgrade().map(|m| m.lock().unwrap().clone()))
            .collect();
        let have = have.map(|m| m.lock().unwrap().clone());
        let floor = usize::from(have.is_some());
        let mut best: Option<(usize, usize)> = None;
        let mut seen = 0;
        for (pos, &i) in self.todo.iter().enumerate() {
            if have.as_ref().is_some_and(|m| !m.has(i)) {
                continue;
            }
            let owners = peers.iter().filter(|m| m.has(i)).count();
            if best.is_none_or(|(o, _)| owners < o) {
                best = Some((owners, pos));
            }
            seen += 1;
            if owners <= floor || seen >= LOOK {
                break;
            }
        }
        let i = self.todo.swap_remove_front(best?.1)?;
        self.state[i] = State::Inflight;
        self.asked.insert(i, (Instant::now(), false));
        Some(i)
    }

    /// Niente da chiedere con [`Self::take`], ma un'altra fonte tiene fermo un pezzo da un po': lo si
    /// chiede anche a questa. Una volta sola per pezzo.
    pub fn take_slow(&mut self, have: Option<&SharedMap>) -> Option<usize> {
        self.take_older(have, SLOW)
    }

    fn take_older(&mut self, have: Option<&SharedMap>, age: Duration) -> Option<usize> {
        if !self.todo.is_empty() {
            return None;
        }
        let have = have.map(|m| m.lock().unwrap().clone());
        let (i, twice) = self
            .asked
            .iter_mut()
            .filter(|(i, (t, twice))| {
                !twice && t.elapsed() >= age && have.as_ref().is_none_or(|m| m.has(**i))
            })
            .max_by_key(|(_, (t, _))| t.elapsed())
            .map(|(i, (_, twice))| (*i, twice))?;
        *twice = true;
        Some(i)
    }

    /// Un pezzo che questa fonte non ha detto di avere. La sua mappa arriva per un'altra strada, che
    /// può interrompersi: se da lei non c'è altro da prendere, si prova.
    pub fn take_unlisted(&mut self) -> Option<usize> {
        let i = self.todo.pop_front()?;
        self.state[i] = State::Inflight;
        self.asked.insert(i, (Instant::now(), false));
        Some(i)
    }

    /// Il pezzo è arrivato. `false` se lo aveva già dato un'altra fonte.
    pub fn finish(&mut self, p: usize) -> bool {
        match self.state[p] {
            State::Done => return false,
            State::Todo => self.todo.retain(|i| *i != p),
            State::Inflight => {}
        }
        self.asked.remove(&p);
        self.state[p] = State::Done;
        self.done += 1;
        true
    }

    pub fn give_back(&mut self, p: usize) {
        if self.state[p] == State::Inflight {
            self.asked.remove(&p);
            self.state[p] = State::Todo;
            self.todo.push_front(p);
        }
    }

    pub fn complete(&self) -> bool {
        self.done == self.total()
    }

    /// Una fonte parziale appena collegata: la sua mappa conta per la rarità finché esiste.
    pub fn add_peer(&mut self, m: &SharedMap) {
        let m = Arc::downgrade(m);
        if !self.peers.iter().any(|p| p.ptr_eq(&m)) {
            self.peers.push(m);
        }
    }

    /// I pezzi che abbiamo adesso, da dire agli altri. `None` se non c'è niente da offrire o se
    /// sono troppi per un messaggio.
    pub fn map(&self) -> Option<PieceMap> {
        if self.done == 0 || self.layout.is_empty() || self.total() > MAX_MAP_PIECES {
            return None;
        }
        let mut m = PieceMap::new(self.total());
        for (i, s) in self.state.iter().enumerate() {
            m.set(i, *s == State::Done);
        }
        Some(m)
    }

    /// Una fonte con questi pezzi ci serve?
    pub fn wants(&self, m: &PieceMap) -> bool {
        m.total() == self.total()
            && self
                .state
                .iter()
                .enumerate()
                .any(|(i, s)| *s != State::Done && m.has(i))
    }

    /// Pezzi per alcuni intervalli di byte di un blob (campionamento): chunk da 1 KiB.
    pub fn add_ranges(&mut self, hash: Hash, size: u64, ranges: &[(u64, u64)]) {
        let num_chunks = size.div_ceil(CHUNK).max(1);
        for &(a, b) in ranges {
            let start = (a / CHUNK).min(num_chunks);
            let end = b.min(size).div_ceil(CHUNK).clamp(start, num_chunks);
            if end > start {
                let bytes = (end * CHUNK).min(size) - start * CHUNK;
                self.push(hash, start, end, bytes, false);
            }
        }
    }

    fn push(&mut self, hash: Hash, start: u64, end: u64, bytes: u64, have: bool) {
        self.specs.push(Piece {
            hash,
            start,
            end,
            bytes,
        });
        self.bytes_total += bytes;
        if have {
            self.state.push(State::Done);
            self.done += 1;
            self.resumed += 1;
            self.bytes_have += bytes;
        } else {
            self.state.push(State::Todo);
            self.todo.push_back(self.specs.len() - 1);
        }
    }

    /// Aggiunge i pezzi di un blob di `size` byte; quelli già completi in locale contano come fatti.
    async fn add_blob(&mut self, store: &Store, hash: Hash, size: u64) {
        self.layout.push((hash, size));
        let all = store
            .remote()
            .local(hash)
            .await
            .is_ok_and(|l| l.is_complete());
        let num_chunks = size.div_ceil(CHUNK).max(1);
        let mut start = 0;
        while start < num_chunks {
            let end = (start + PIECE_CHUNKS).min(num_chunks);
            let bytes = (end * CHUNK).min(size).saturating_sub(start * CHUNK);
            let have = all || {
                let r = GetRequest::blob_ranges(
                    hash,
                    ChunkRanges::from(bao_tree::ChunkNum(start)..bao_tree::ChunkNum(end)),
                );
                store
                    .remote()
                    .local_for_request(r)
                    .await
                    .is_ok_and(|l| l.is_complete())
            };
            self.push(hash, start, end, bytes, have);
            start = end;
        }
    }

    /// Ordine casuale: se tutti cominciassero dall'inizio avrebbero gli stessi pezzi e niente da
    /// scambiarsi. Per un file solo, prima l'ultimo pezzo: prova la dimensione vera, e chi lo ha
    /// può far cominciare anche chi non ha ancora trovato una fonte completa.
    fn shuffle(&mut self) {
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).expect("generatore casuale del sistema");
        let last = self.specs.len().wrapping_sub(1);
        let single = self.layout.len() == 1;
        self.todo.make_contiguous().sort_by_cached_key(|i| {
            let h = blake3::keyed_hash(&key, &(*i as u64).to_le_bytes());
            (!(single && *i == last), *h.as_bytes())
        });
    }

    /// Ricorda le dimensioni vere: alla ripresa si può ricominciare anche da sole fonti parziali.
    pub fn save_layout(&self, path: &Path) -> Result<()> {
        if self.layout.is_empty() {
            return Ok(());
        }
        let list: Vec<(String, u64)> = self
            .layout
            .iter()
            .map(|(h, s)| (h.to_hex().to_string(), *s))
            .collect();
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = path.with_extension("nuovo");
        std::fs::write(&tmp, serde_json::to_vec(&list)?)?;
        std::fs::rename(tmp, path)?;
        Ok(())
    }
}

/// Le dimensioni salvate da [`Pieces::save_layout`].
pub fn load_layout(path: &Path) -> Result<Vec<(Hash, u64)>> {
    let list: Vec<(String, u64)> = serde_json::from_slice(&std::fs::read(path)?)?;
    ensure!(!list.is_empty(), "vuoto");
    list.into_iter().map(|(h, s)| Ok((h.parse()?, s))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB4: u64 = 4 << 20;

    async fn pieces(n: u64) -> Pieces {
        let store = iroh_blobs::store::mem::MemStore::new();
        Pieces::from_layout(&store, &[(Hash::new(b"x"), n * MIB4 - 10)]).await
    }

    fn map(total: usize, have: &[usize]) -> SharedMap {
        let mut m = PieceMap::new(total);
        have.iter().for_each(|i| m.set(*i, true));
        Arc::new(Mutex::new(m))
    }

    #[test]
    fn mappa_sul_filo() {
        let mut m = PieceMap::new(10);
        assert!(m.is_empty());
        m.set(9, true);
        m.set(3, true);
        m.set(3, false);
        m.set(10, true); // fuori: ignorato
        let back = PieceMap::from_wire(10, m.wire()).unwrap();
        assert_eq!(back, m);
        assert!(back.has(9) && !back.has(3) && !back.has(10));
        assert!(PieceMap::from_wire(10, vec![0; 3]).is_none());
        assert!(PieceMap::from_wire(0, vec![]).is_none());
        assert!(PieceMap::from_wire(MAX_MAP_PIECES + 1, vec![0; MAX_MAP_PIECES / 8 + 1]).is_none());
    }

    #[tokio::test]
    async fn ordine_casuale_con_l_ultimo_davanti() {
        let mut firsts = std::collections::HashSet::new();
        for _ in 0..8 {
            let mut p = pieces(50).await;
            assert_eq!(p.take(None), Some(49));
            firsts.insert(p.take(None).unwrap());
            let mut rest: Vec<usize> = std::iter::from_fn(|| p.take(None)).collect();
            assert_eq!(rest.len(), 48);
            rest.sort();
            rest.dedup();
            assert_eq!(rest.len(), 48);
        }
        assert!(firsts.len() > 2, "{firsts:?}");
    }

    #[tokio::test]
    async fn prima_i_piu_rari() {
        let mut p = pieces(6).await;
        let a = map(6, &[0, 1, 2, 5]);
        let b = map(6, &[1, 2, 5]);
        p.add_peer(&a);
        p.add_peer(&b);
        p.add_peer(&b);
        assert_eq!(p.peers.len(), 2);
        // Alla fonte completa si chiede quello che nessun altro ha.
        let mut x = [p.take(None).unwrap(), p.take(None).unwrap()];
        x.sort();
        assert_eq!(x, [3, 4]);
        // Ad `a` quello che ha solo lei; a `b` solo i suoi.
        assert_eq!(p.take(Some(&a)), Some(0));
        let from_b: Vec<usize> = std::iter::from_fn(|| p.take(Some(&b))).collect();
        assert_eq!(from_b.len(), 3);
        assert!(from_b.iter().all(|i| [1, 2, 5].contains(i)));
        assert_eq!(p.take(None), None);
        p.give_back(1);
        // Una fonte sparita non conta più.
        drop(a);
        assert_eq!(p.take(Some(&b)), Some(1));
        assert!(!p.complete());
    }

    #[tokio::test]
    async fn un_pezzo_fermo_si_chiede_anche_ad_altri() {
        let mut p = pieces(2).await;
        let (x, y) = (p.take(None).unwrap(), p.take(None).unwrap());
        let m = map(2, &[x]);
        assert_eq!(p.take_slow(Some(&m)), None, "è appena stato chiesto");
        assert_eq!(p.take_older(Some(&m), Duration::ZERO), Some(x));
        assert_eq!(
            p.take_older(Some(&m), Duration::ZERO),
            None,
            "una volta sola"
        );
        // La prima fonte rinuncia, la seconda lo porta: è fatto, e non si chiede più.
        p.give_back(x);
        assert!(p.finish(x) && !p.finish(x));
        assert_eq!(p.take(None), None);
        p.give_back(y);
        // Fuori dalla mappa: si prova lo stesso.
        assert_eq!(p.take(Some(&m)), None);
        assert_eq!(p.take_unlisted(), Some(y));
        assert!(p.finish(y) && p.complete());
    }

    #[tokio::test]
    async fn cosa_si_offre_e_cosa_serve() {
        let mut p = pieces(4).await;
        assert!(p.map().is_none(), "ancora niente");
        let i = p.take(None).unwrap();
        assert!(p.map().is_none(), "in arrivo non vuol dire arrivato");
        p.finish(i);
        let m = p.map().unwrap();
        assert!((0..4).all(|k| m.has(k) == (k == i)));
        assert!(!p.wants(&m), "sono i nostri");
        let other = map(4, &[(i + 1) % 4]);
        assert!(p.wants(&other.lock().unwrap()));
        assert!(
            !p.wants(&map(5, &[0, 1, 2]).lock().unwrap()),
            "altra divisione"
        );
    }

    #[tokio::test]
    async fn dimensioni_ricordate() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("pezzi/x.json");
        let p = pieces(4).await;
        p.save_layout(&f).unwrap();
        assert_eq!(
            load_layout(&f).unwrap(),
            vec![(Hash::new(b"x"), 4 * MIB4 - 10)]
        );
        std::fs::write(&f, "[]").unwrap();
        assert!(load_layout(&f).is_err());
    }
}
