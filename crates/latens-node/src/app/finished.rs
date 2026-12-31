//! Il file scaricato resta disponibile: a download finito lo si continua a fornire, dalla cartella
//! dell'utente, e dopo qualche ora entra nel catalogo.
//!
//! Non con lo pseudonimo principale, che direbbe a tutti "chi pubblica queste cose ha scaricato
//! queste altre", ma con uno usato solo per i download, che cambia ogni mese. Se ne tengono al
//! massimo due: quello del mese e quello di prima. Durante il mese i file di quello di prima se ne
//! vanno uno alla volta: quelli che hanno altre fonti escono dal catalogo, quelli rari passano
//! allo pseudonimo attuale, perché non spariscano dalla rete.
//!
//! Ogni pseudonimo ha identità, registro, testa e casella postale sue, in una cartella sua. Resta
//! tutto spento finché l'utente non accetta ([`App::news`]).

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::Result;
use iroh_blobs::Hash;
use latens::{catalog::ContentKind, proto::Bytes32};
use serde::{Deserialize, Serialize};
use tokio::task::AbortHandle;

use super::{
    feed_sync::{LocalFeed, Wanted},
    now_secs, App, DlKind, DlState,
};
use crate::{
    catalog::Identity,
    control::{Control, Scope},
    heads::{self, Head},
    inbox::Inbox,
    presence,
    session::Provider,
};

/// Cartella con lo stato e gli pseudonimi, dentro quella dei dati.
const DIR: &str = "pseudonimi";
const STATE: &str = "stato.json";
const TICK: Duration = Duration::from_secs(60);
/// Ogni quanto si ricontrolla che i file dell'utente siano ancora quelli.
const CHECK_EVERY: u64 = 10 * 60;
const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
/// Un file compare nel catalogo tra 6 e 24 ore dopo la fine: l'ora in cui compare non deve dire
/// quando è stato scaricato.
const APPEAR_MIN: u64 = 6 * HOUR;
const APPEAR_SPREAD: u64 = 18 * HOUR;
/// Vita di uno pseudonimo: circa un mese, non uguale per tutti.
const NAME_MIN: u64 = 29 * DAY;
const NAME_SPREAD: u64 = 4 * DAY;
/// In quanto tempo i file dello pseudonimo di prima se ne vanno.
const MOVE_SPREAD: u64 = 25 * DAY;
/// Un file che passa a un altro pseudonimo resta anche in quello di prima per un po': se sparisse
/// da uno mentre compare nell'altro li collegherebbe.
const OVERLAP_MIN: u64 = DAY;
const OVERLAP_SPREAD: u64 = 2 * DAY;
/// Un file che non si trova più resta nel catalogo ancora un po': può essere un disco esterno o di
/// rete che torna.
const GRACE: u64 = 30 * 60;
/// Con almeno tante altre fonti complete un file non è raro.
const ENOUGH: u64 = 2;

/// Uno pseudonimo dei download; il nome è quello della sua cartella (casuale, solo locale).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Name {
    dir: String,
    /// Da quest'ora i file nuovi vanno a uno pseudonimo nuovo.
    renew_at: u64,
    /// Vuoto: resta acceso fino a quest'ora, perché gli altri vedano che i suoi file non ci sono
    /// più. Se si chiudesse subito lo conterebbero ancora per settimane tra le fonti.
    #[serde(default)]
    close_at: Option<u64>,
}

/// Sotto quale pseudonimo un file è nel catalogo, e fino a quando se ha già un'altra casa.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Place {
    name: String,
    leave_at: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Item {
    pub hash: String,
    folder: bool,
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    /// Date e dimensioni dei file sul disco: se cambiano non è più quello scaricato.
    print: String,
    sha: Option<String>,
    flags: u32,
    /// SHA-256 e segni calcolati: può entrare nel catalogo.
    ready: bool,
    appear_at: u64,
    places: Vec<Place>,
    /// Quando lascia lo pseudonimo di prima.
    move_at: Option<u64>,
    /// Uscito dal catalogo perché ha abbastanza altre fonti.
    out: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct State {
    /// Dal più vecchio; l'ultimo è quello attuale.
    names: Vec<Name>,
    items: Vec<Item>,
}

/// Numero a caso sotto `n`.
fn random_below(n: u64) -> u64 {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).expect("generatore casuale del sistema");
    u64::from_le_bytes(b) % n.max(1)
}

impl State {
    /// Lo pseudonimo per i file nuovi; ne comincia un altro se il suo mese è finito.
    fn current(&mut self, others: &impl Fn(&str) -> u64, now: u64) -> String {
        if let Some(n) = self.names.last().filter(|n| now < n.renew_at) {
            return n.dir.clone();
        }
        let dir: String = (0..8)
            .map(|_| format!("{:02x}", random_below(256)))
            .collect();
        self.names.push(Name {
            dir: dir.clone(),
            renew_at: now + scaled(NAME_MIN) + random_below(scaled(NAME_SPREAD)),
            close_at: None,
        });
        while self.names.len() > 2 {
            // Di norma è già vuoto; se il nodo è stato spento a lungo, i suoi file escono adesso.
            let gone = self.names.remove(0).dir;
            for i in &mut self.items {
                let had = i.places.len();
                i.places.retain(|p| p.name != gone);
                if had > 0 && i.places.is_empty() {
                    i.settle(&dir, others);
                }
            }
        }
        for i in &mut self.items {
            if i.places
                .iter()
                .any(|p| p.name != dir && p.leave_at.is_none())
            {
                i.move_at = Some(now + random_below(scaled(MOVE_SPREAD)));
            }
        }
        dir
    }

    /// Un passo: fa entrare, spostare e uscire i file. Restituisce gli pseudonimi da chiudere.
    fn step(&mut self, on: bool, others: impl Fn(&str) -> u64, now: u64) -> Vec<String> {
        let before: Vec<String> = self.names.iter().map(|n| n.dir.clone()).collect();
        if on && self.items.iter().any(|i| i.places.is_empty() && !i.out) {
            // Anche prima che il primo file debba comparire: la prova di lavoro richiede minuti.
            self.current(&others, now);
        }
        let current = self.names.last().map(|n| n.dir.clone()).unwrap_or_default();
        for i in &mut self.items {
            if i.out && others(&i.hash) == 0 {
                // Le altre fonti sono sparite: torna, senza fretta.
                i.out = false;
                i.appear_at = now + random_below(scaled(DAY));
            }
            if i.places.is_empty() && !i.out && i.ready && now >= i.appear_at {
                i.places.push(Place {
                    name: current.clone(),
                    leave_at: None,
                });
            }
            if i.move_at.is_some_and(|t| now >= t) {
                i.move_at = None;
                let old = std::mem::take(&mut i.places);
                i.settle(&current, &others);
                if !i.out {
                    let leave = now + scaled(OVERLAP_MIN) + random_below(scaled(OVERLAP_SPREAD));
                    i.places.extend(old.into_iter().map(|p| Place {
                        leave_at: Some(p.leave_at.unwrap_or(leave)),
                        ..p
                    }));
                }
            }
            i.places.retain(|p| p.leave_at.is_none_or(|t| now < t));
        }
        // Chiusi: quello di prima quando è vuoto, e anche l'attuale se il suo mese è finito.
        let items = &self.items;
        let used = |dir: &str| {
            let here = |i: &Item| i.places.iter().any(|p| p.name == dir);
            items.iter().any(here)
        };
        let waiting = items.iter().any(|i| i.places.is_empty() && !i.out);
        for n in &mut self.names {
            let busy = on && (used(&n.dir) || (n.dir == current && (waiting || now < n.renew_at)));
            n.close_at = match busy {
                true => None,
                false => n.close_at.or(Some(now + scaled(DAY))),
            };
        }
        self.names.retain(|n| n.close_at.is_none_or(|t| now < t));
        before
            .into_iter()
            .filter(|d| !self.names.iter().any(|n| n.dir == *d))
            .collect()
    }
}

impl Item {
    /// Fuori dal catalogo se ha abbastanza altre fonti, altrimenti sotto `name`.
    fn settle(&mut self, name: &str, others: &impl Fn(&str) -> u64) {
        self.move_at = None;
        self.out = others(&self.hash) >= ENOUGH;
        if !self.out {
            self.places = vec![Place {
                name: name.to_string(),
                leave_at: None,
            }];
        }
    }

    fn kind(&self) -> ContentKind {
        match self.folder {
            true => ContentKind::Folder,
            false => ContentKind::File,
        }
    }
}

/// Uno pseudonimo in funzione.
struct Live {
    dir: PathBuf,
    identity: Arc<Identity>,
    inbox: Arc<Inbox>,
    scope: Scope,
    feed: LocalFeed,
    /// Può mostrarsi: come lo pseudonimo principale, ma qualche minuto dopo.
    visible: tokio::sync::watch::Sender<bool>,
    /// Momento casuale della testa in ogni slot.
    key: Bytes32,
    wrote: u64,
    tasks: Vec<AbortHandle>,
}

impl Drop for Live {
    fn drop(&mut self) {
        self.tasks.iter().for_each(|t| t.abort());
    }
}

/// Un contenuto da servire: casella postale (`None` = solo tabella delle richieste), hash, e se si
/// osserva anche la tabella.
type Key = (Option<Scope>, Hash, bool);

#[derive(Default)]
pub(super) struct Finished {
    state: std::sync::Mutex<State>,
    live: tokio::sync::Mutex<HashMap<String, Live>>,
    serving: std::sync::Mutex<HashMap<Key, (AbortHandle, ContentKind)>>,
    /// Gli pseudonimi usati da questo nodo dall'avvio.
    ids: std::sync::Mutex<HashSet<Bytes32>>,
    pub changed: tokio::sync::Notify,
}

impl Finished {
    pub(super) fn load(data_dir: &Path) -> Self {
        let state = std::fs::read(data_dir.join(DIR).join(STATE))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            state: std::sync::Mutex::new(state),
            ..Default::default()
        }
    }

    /// Contenuti serviti qui, da non cancellare dallo store.
    pub(super) fn serving(&self) -> Vec<(Hash, ContentKind)> {
        let s = self.serving.lock().unwrap();
        s.iter().map(|((_, h, _), (_, k))| (*h, *k)).collect()
    }

    pub(super) fn items(&self) -> Vec<Item> {
        self.state.lock().unwrap().items.clone()
    }

    /// Tolto dalla lista dei download: si smette subito, il resto lo fa il giro.
    pub(super) fn forget(&self, hash: Hash) {
        self.serving.lock().unwrap().retain(|(_, h, _), (task, _)| {
            if *h == hash {
                task.abort();
            }
            *h != hash
        });
        self.changed.notify_one();
    }
}

/// Dimensione e data di ogni file, in una riga sola; `None` se ne manca uno.
fn print_of(files: &[PathBuf]) -> Option<(String, u64)> {
    let (mut h, mut total) = (blake3::Hasher::new(), 0);
    for f in files {
        let m = std::fs::metadata(f).ok().filter(|m| m.is_file())?;
        let t = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH);
        h.update(&m.len().to_le_bytes());
        h.update(&t.map_or(0, |d| d.as_secs()).to_le_bytes());
        total += m.len();
    }
    Some((h.finalize().to_hex().to_string(), total))
}

/// Il contenuto del file è ancora quello.
fn same_content(path: &Path, hash: Hash) -> bool {
    let mut h = blake3::Hasher::new();
    let read = std::fs::File::open(path).and_then(|mut f| std::io::copy(&mut f, &mut h));
    read.is_ok() && h.finalize().as_bytes() == hash.as_bytes()
}

/// Al banco di prova un giorno può durare pochi secondi, e un mese in proporzione.
fn scaled(secs: u64) -> u64 {
    match test_secs("LATENS_GIORNO") {
        Some(day) => secs * day / DAY,
        None => secs,
    }
}

/// Al banco di prova: secondi di attesa prima del catalogo, e nessuna tolleranza.
const WAIT: &str = "LATENS_SCARICATI_ATTESA";

fn test_secs(name: &str) -> Option<u64> {
    crate::control::diag_env(name).ok()?.parse().ok()
}

impl App {
    /// Tutti gli pseudonimi di questo nodo.
    pub(crate) fn own_names(&self) -> HashSet<Bytes32> {
        let mut s = self.finished.ids.lock().unwrap().clone();
        s.insert(self.identity.public());
        s
    }

    fn keeps_downloads(&self) -> bool {
        let c = self.config.lock().unwrap();
        c.share_downloads == Some(true) && c.share_finished == Some(true)
    }

    /// Questo download finito viene fornito agli altri.
    pub(super) fn is_kept(&self, hash: &str) -> bool {
        let s = self.finished.state.lock().unwrap();
        s.items.iter().any(|i| i.hash == hash)
    }

    pub(super) async fn finished_loop(self: Arc<Self>) {
        let mut checked: HashMap<String, u64> = HashMap::new();
        loop {
            self.finished_step(&mut checked).await;
            tokio::select! {
                _ = tokio::time::sleep(TICK) => {}
                _ = self.finished.changed.notified() => {}
            }
        }
    }

    async fn finished_step(self: &Arc<Self>, checked: &mut HashMap<String, u64>) {
        let Some(control) = self.control.get().cloned() else {
            return;
        };
        let on = self.keeps_downloads();
        let old = self.finished.state.lock().unwrap().clone();
        let mut state = old.clone();
        self.refresh_items(&mut state, on, checked).await;
        let own = self.own_names();
        let others = |h: &str| {
            let Ok(hash) = h.parse::<Hash>() else {
                return 0;
            };
            let db = self.catalog_db.lock().unwrap();
            db.others_with(hash.as_bytes(), &own).unwrap_or(0)
        };
        let closing = state.step(on, others, now_secs());
        if state != old {
            let dir = self.data_dir.join(DIR);
            let _ = std::fs::create_dir_all(&dir);
            if let Ok(b) = serde_json::to_vec_pretty(&state) {
                let _ = std::fs::write(dir.join(STATE), b);
            }
            *self.finished.state.lock().unwrap() = state.clone();
        }
        let mut live = self.finished.live.lock().await;
        for dir in closing {
            if let Some(mut l) = live.remove(&dir) {
                let end = self.write_name_head(&control, &mut l, false);
                let _ = tokio::time::timeout(Duration::from_secs(30), end).await;
            }
            let _ = std::fs::remove_dir_all(self.data_dir.join(DIR).join(&dir));
        }
        for n in &state.names {
            if !live.contains_key(&n.dir) {
                match self.open_name(&control, &n.dir).await {
                    Ok(l) => {
                        live.insert(n.dir.clone(), l);
                    }
                    Err(e) => eprintln!("pseudonimo dei download: {e:#}"),
                }
            }
            let Some(l) = live.get_mut(&n.dir) else {
                continue;
            };
            if let Err(e) = self.update_name(&control, l, &n.dir, &state.items).await {
                eprintln!("pseudonimo dei download: {e:#}");
            }
        }
        self.serve_finished(&control, &live, &state.items);
    }

    /// Aggiunge i download finiti, toglie quelli che l'utente ha tolto, cambiato o cancellato, e
    /// prepara i nuovi per il catalogo.
    async fn refresh_items(
        self: &Arc<Self>,
        state: &mut State,
        on: bool,
        checked: &mut HashMap<String, u64>,
    ) {
        let now = now_secs();
        let mut read_one = false;
        let every = test_secs(WAIT).map_or(CHECK_EVERY, |_| 0);
        let mut done: Vec<(Hash, bool, String, PathBuf)> = Vec::new();
        if on {
            for d in self.downloads.lock().unwrap().iter() {
                let ours = d.state == DlState::Completato
                    && d.keep
                    && !matches!(d.kind, DlKind::Private(_));
                if let (true, Some(p)) = (ours, &d.path) {
                    done.push((d.hash, d.kind == DlKind::Folder, d.name.clone(), p.clone()));
                }
            }
        }
        // Già condiviso dall'utente con lo pseudonimo principale: non serve altro.
        done.retain(|(h, ..)| {
            !self.provided.lock().unwrap().contains_key(h)
                && self.blocked_reason(h.as_bytes()).is_none()
        });
        let mut items: HashMap<String, Item> = std::mem::take(&mut state.items)
            .into_iter()
            .map(|i| (i.hash.clone(), i))
            .collect();
        for (hash, folder, name, path) in done {
            let hex = hash.to_hex().to_string();
            let old = items.remove(&hex).filter(|i| i.path == path);
            let fresh = |t: &u64| now.saturating_sub(*t) < every;
            if let Some(i) = old.clone().filter(|i| i.ready) {
                if checked.get(&hex).is_some_and(fresh) {
                    state.items.push(i);
                    continue;
                }
            }
            let Some(files) = self.files_of(hash, folder, &path).await else {
                continue;
            };
            let known = old.as_ref().map(|i| i.print.clone());
            let ready = old.as_ref().is_some_and(|i| i.ready);
            let read = tokio::task::spawn_blocking(move || {
                let paths: Vec<PathBuf> = files.iter().map(|(p, _)| p.clone()).collect();
                let Some((print, size)) = print_of(&paths) else {
                    return Err(());
                };
                // Data diversa: può essere il disco (o una copia), oppure un altro contenuto.
                let changed = known.is_some_and(|k| k != print);
                let same = !changed || files.iter().all(|(p, h)| same_content(p, *h));
                Ok(same.then_some((print, size, paths)))
            })
            .await;
            let (print, size, paths) = match (read, old.clone()) {
                (Ok(Ok(Some(r))), _) => r,
                (Ok(Err(())), Some(i)) => {
                    let since = *checked.entry(hex.clone()).or_insert(now);
                    if test_secs(WAIT).is_none() && now.saturating_sub(since) < GRACE {
                        state.items.push(i);
                    }
                    continue;
                }
                _ => continue,
            };
            checked.insert(hex.clone(), now);
            let mut item = old.unwrap_or_else(|| {
                let wait = match test_secs(WAIT) {
                    Some(s) => s,
                    None => APPEAR_MIN + random_below(APPEAR_SPREAD),
                };
                Item {
                    hash: hex.clone(),
                    folder,
                    name,
                    path: path.clone(),
                    size,
                    print: String::new(),
                    sha: None,
                    flags: 0,
                    ready: false,
                    appear_at: now + wait,
                    places: Vec::new(),
                    move_at: None,
                    out: false,
                }
            });
            item.print = print;
            // La prima volta si fornisce subito; la lettura dell'intero file viene dopo, una per giro.
            if !ready && !read_one && self.is_kept(&hex) {
                read_one = true;
                let protected = if folder {
                    super::analyze_folder(paths).await
                } else {
                    let (sha, protected) = super::analyze_file(&path, true).await;
                    item.sha = sha;
                    protected
                };
                item.flags = match protected.is_empty() {
                    true => 0,
                    false => crate::feed::flags::PROTECTED,
                };
                item.ready = true;
            } else if !ready {
                self.finished.changed.notify_one();
            }
            state.items.push(item);
        }
        state.items.sort_by(|a, b| a.hash.cmp(&b.hash));
        checked.retain(|h, _| state.items.iter().any(|i| i.hash == *h));
    }

    /// I file sul disco di un contenuto, con il loro hash; `None` se lo store non li ha più tutti.
    async fn files_of(
        &self,
        hash: Hash,
        folder: bool,
        path: &Path,
    ) -> Option<Vec<(PathBuf, Hash)>> {
        let files = if folder {
            let c = iroh_blobs::format::collection::Collection::load(hash, &self.store)
                .await
                .ok()?;
            c.iter()
                .map(|(rel, h)| (path.join(crate::content::safe_relative(rel)), *h))
                .collect()
        } else {
            vec![(path.to_path_buf(), hash)]
        };
        for (_, h) in &files {
            if !self.store.blobs().has(*h).await.unwrap_or(false) {
                return None;
            }
        }
        Some(files)
    }

    async fn open_name(self: &Arc<Self>, control: &Control, name: &str) -> Result<Live> {
        let dir = self.data_dir.join(DIR).join(name);
        std::fs::create_dir_all(&dir)?;
        let identity = Arc::new(Identity::load_key(&dir)?);
        let public = identity.public();
        self.finished.ids.lock().unwrap().insert(public);
        // Mai zero, che è lo pseudonimo principale.
        let scope = u64::from_le_bytes(public[..8].try_into().expect("8 byte")) | 1;
        let inbox = Arc::new(Inbox::load_or_create(&dir, scope)?);
        let visible = tokio::sync::watch::Sender::new(false);
        let mut tasks = Vec::new();
        if !identity.is_proven() {
            let (id, me) = (identity.clone(), self.clone());
            let work = async move {
                crate::relays::long_work(move || {
                    id.pow();
                })
                .await;
                me.finished.changed.notify_one();
            };
            tasks.push(tokio::spawn(work).abort_handle());
        }
        let (mut main, own) = (self.visible.subscribe(), visible.clone());
        let follow = async move {
            loop {
                let on = *main.borrow_and_update();
                if on && test_secs("LATENS_APPEAR_NOW") != Some(1) {
                    tokio::select! {
                        _ = tokio::time::sleep(presence::random_up_to(presence::APPEAR_SPREAD)) => {}
                        r = main.changed() => if r.is_err() { return } else { continue },
                    }
                }
                own.send_replace(on);
                if main.changed().await.is_err() {
                    return;
                }
            }
        };
        tasks.push(tokio::spawn(follow).abort_handle());
        let feed = LocalFeed::load(&dir);
        let mut live = Live {
            dir,
            identity,
            inbox,
            scope,
            feed,
            visible,
            key: super::random_key(),
            wrote: 0,
            tasks,
        };
        if live.feed.seq > 0 {
            live.open_inbox(control);
        }
        Ok(live)
    }

    /// Porta il registro di uno pseudonimo ai file che deve avere, e ne tiene viva la testa.
    async fn update_name(
        self: &Arc<Self>,
        control: &Control,
        l: &mut Live,
        name: &str,
        items: &[Item],
    ) -> Result<()> {
        if !l.identity.is_proven() {
            return Ok(());
        }
        let mut wanted = Wanted::default();
        for i in items {
            if !i.places.iter().any(|p| p.name == name) {
                continue;
            }
            let entry = (i.folder as u8, i.size, i.name.clone());
            wanted.entries.insert(i.hash.clone(), entry);
            if let Some(s) = &i.sha {
                wanted.sha.insert(i.hash.clone(), s.clone());
            }
            if i.flags != 0 {
                wanted.flags.insert(i.hash.clone(), i.flags);
            }
        }
        let first = l.feed.seq == 0;
        let mut feed = l.feed.clone();
        let changed = self.write_feed(&l.identity, &mut feed, wanted).await?;
        if changed.is_some() {
            feed.save(&l.dir);
            l.feed = feed;
            if first {
                l.open_inbox(control);
            }
        }
        if l.feed.seq == 0 {
            return Ok(());
        }
        let now = now_secs();
        let slot = presence::slot_start(now);
        let due = l.feed.closed
            || l.feed.last_head.is_none_or(|(t, seq)| {
                seq != l.feed.seq
                    || t < presence::alive_since(now)
                    || (t < slot && now >= presence::write_at(&l.key, slot))
            });
        if due || self.name_head_lost(l) {
            self.write_name_head(control, l, true).await?;
        }
        Ok(())
    }

    /// Nell'ultima lettura della directory la testa di questo pseudonimo non c'era: casella
    /// sovrascritta da un altro.
    fn name_head_lost(&self, l: &Live) -> bool {
        let read = {
            let st = self.catalog_status.lock().unwrap();
            st.last_sync.filter(|_| st.groups_failed == 0)
        };
        let seen = self.online_publishers.lock().unwrap();
        l.wrote > 0
            && read.is_some_and(|t| t > l.wrote + 120)
            && !seen.is_empty()
            && !seen.contains(&l.identity.public())
    }

    async fn write_name_head(&self, control: &Control, l: &mut Live, online: bool) -> Result<()> {
        let now = now_secs();
        let last = l.feed.last_head;
        let seen = !l.feed.closed && last.is_some_and(|(t, _)| t >= presence::alive_since(now));
        if (online && !*l.visible.borrow()) || (!online && !seen) {
            return Ok(());
        }
        let head = Head::with_ext(
            &l.identity,
            l.feed.seq,
            l.feed.last_block,
            l.feed.snapshot,
            presence::head_time(now, last.map(|h| h.0)),
            online,
            // Solo la casella: liste e versioni di prova farebbero riconoscere il nodo.
            vec![(heads::HEAD_EXT_INBOX, l.inbox.public().to_vec())],
            self.updates.declared(crate::update::current()),
        );
        let slot = heads::publish_head(control, &head, l.feed.head_slot, now).await?;
        l.wrote = now;
        l.feed.head_slot = Some(slot);
        l.feed.last_head = Some((head.time, head.seq));
        l.feed.closed = !online;
        l.feed.save(&l.dir);
        Ok(())
    }

    /// Alla chiusura del programma: i file di questi pseudonimi risultano subito spenti.
    pub(super) async fn close_names(&self, control: &Control) {
        for l in self.finished.live.lock().await.values_mut() {
            l.visible.send_replace(false);
            let _ = self.write_name_head(control, l, false).await;
        }
    }

    /// Comincia a servire ciò che manca e smette con ciò che non serve più. I trasferimenti già
    /// aperti finiscono comunque.
    fn serve_finished(&self, control: &Control, live: &HashMap<String, Live>, items: &[Item]) {
        let mut wanted: HashMap<Key, (u64, ContentKind)> = HashMap::new();
        let listed: HashSet<Hash> = {
            let d = self.downloads.lock().unwrap();
            d.iter().map(|d| d.hash).collect()
        };
        for i in items {
            let here = |h: &Hash| listed.contains(h) && i.path.exists();
            let Some(hash) = i.hash.parse().ok().filter(here) else {
                continue;
            };
            // La tabella delle richieste la osserva uno solo; chi non è nel catalogo non lo dice
            // dalla casella.
            let mut scopes = i.places.iter().filter_map(|p| live.get(&p.name));
            let first = scopes.next().map(|l| l.scope);
            wanted.insert((first, hash, true), (i.size, i.kind()));
            for l in scopes {
                wanted.insert((Some(l.scope), hash, false), (i.size, i.kind()));
            }
        }
        for l in live.values() {
            for b in &l.feed.blocks {
                let key = (Some(l.scope), Hash::from_bytes(*b), false);
                wanted.insert(key, (0, ContentKind::File));
            }
        }
        let mut serving = self.finished.serving.lock().unwrap();
        serving.retain(|k, (task, _)| {
            let keep = wanted.contains_key(k) && !task.is_finished();
            if !keep {
                task.abort();
            }
            keep
        });
        for (key, (size, kind)) in wanted {
            serving.entry(key).or_insert_with(|| {
                let (scope, hash, table) = key;
                let provider = Arc::new(Provider {
                    kind,
                    control: control.clone(),
                    store: self.store.clone(),
                    relays: self.relays.clone(),
                    hash,
                    size,
                    slots: self.slots.clone(),
                    table,
                    inbox: scope,
                    partial: None,
                });
                (tokio::spawn(provider.serve()).abort_handle(), kind)
            });
        }
    }
}

impl Live {
    fn open_inbox(&mut self, control: &Control) {
        let run = self
            .inbox
            .clone()
            .run(control.clone(), self.visible.subscribe());
        self.tasks.push(tokio::spawn(run).abort_handle());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(h: &str, appear_at: u64) -> Item {
        Item {
            hash: h.into(),
            folder: false,
            name: h.into(),
            path: h.into(),
            size: 1,
            print: String::new(),
            sha: None,
            flags: 0,
            ready: true,
            appear_at,
            places: Vec::new(),
            move_at: None,
            out: false,
        }
    }

    fn homes(s: &State, h: &str) -> Vec<String> {
        let i = s.items.iter().find(|i| i.hash == h).unwrap();
        i.places.iter().map(|p| p.name.clone()).collect()
    }

    /// Tre mesi, un passo all'ora: mai più di due pseudonimi, il raro sempre nel catalogo.
    #[test]
    fn i_mesi_passano_e_i_rari_restano() {
        let mut s = State {
            items: vec![item("raro", 10 * HOUR), item("comune", 12 * HOUR)],
            ..Default::default()
        };
        let others = |h: &str| if h == "comune" { 5 } else { 0 };
        assert!(s.step(true, others, 0).is_empty());
        assert_eq!((s.names.len(), homes(&s, "raro").len()), (1, 0));
        let (mut seen, mut closed) = (HashSet::new(), 0);
        for t in 10..24 * 100 {
            // Un download nuovo ogni giorno.
            if t % 24 == 0 {
                s.items
                    .push(item(&format!("altro{t}"), t * HOUR + APPEAR_MIN));
            }
            closed += s.step(true, others, t * HOUR).len();
            assert!(s.names.len() <= 2);
            let h = homes(&s, "raro");
            assert!(!h.is_empty(), "ora {t}");
            seen.extend(h);
            let known = |p: &Place| s.names.iter().any(|n| n.dir == p.name);
            assert!(s.items.iter().flat_map(|i| &i.places).all(known));
        }
        assert!(seen.len() >= 3, "il raro cambia pseudonimo: {seen:?}");
        assert!(closed >= 1);
        assert!(homes(&s, "comune").is_empty());
        // Spariti gli altri, torna.
        for t in 2400..2430 {
            s.step(true, |_| 0, t * HOUR);
        }
        assert_eq!(homes(&s, "comune").len(), 1);
    }

    #[test]
    fn spento_a_lungo_e_disattivato() {
        let mut s = State {
            items: vec![item("a", 0)],
            ..Default::default()
        };
        s.step(true, |_| 0, 0);
        s.items.push(item("b", 40 * DAY));
        s.step(true, |_| 0, 40 * DAY);
        assert_eq!(s.names.len(), 2);
        // Riacceso dopo mesi, con un download nuovo: il più vecchio se ne va, il file no.
        s.items.push(item("c", 200 * DAY));
        let closed = s.step(true, |_| 0, 200 * DAY);
        assert_eq!((closed.len(), s.names.len()), (1, 2));
        assert_eq!(homes(&s, "a"), [s.names[1].dir.clone()]);
        s.items.clear();
        // Un giorno per ritirare i file, poi si chiude tutto.
        assert!(s.step(false, |_| 0, 201 * DAY).is_empty());
        assert_eq!(s.step(false, |_| 0, 202 * DAY).len(), 2);
        assert!(s.names.is_empty());
    }
}
