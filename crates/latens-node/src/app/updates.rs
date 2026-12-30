//! Aggiornamenti del nodo acceso: impara dai relay cosa c'è di nuovo, lo dice nell'interfaccia e, se
//! l'utente lo vuole, installa da sé. Dopo un aggiornamento controlla che il nodo stia bene; se no
//! rimette la versione di prima.

use super::*;
use crate::update::{
    self,
    fetch::Web,
    install::{self, Kind},
    store::{self, Pending, Plan},
    Channel,
};

/// Ogni quanto si guarda se è ora di fare qualcosa.
const TICK: Duration = Duration::from_secs(60);
/// Primo giro dopo l'avvio, giri normali, e giri finché non si sa niente.
const FIRST: Duration = Duration::from_secs(4 * 60);
const EVERY: Duration = Duration::from_secs(6 * 3600);
const RETRY: Duration = Duration::from_secs(3600);
/// Relay a cui si chiede a ogni giro.
const ASK: usize = 3;
/// Un relay guarda sul web ogni tre ore circa: gli altri nodi mai.
const WEB_EVERY: Duration = Duration::from_secs(3 * 3600);
/// Trasferimenti in corso: si aspetta, ma non più di un giorno.
const BUSY_WAIT: i64 = 24 * 3600;
/// Dopo un aggiornamento il nodo deve rientrare in rete entro questo tempo.
const HEALTH: Duration = Duration::from_secs(15 * 60);
/// Avvii finiti male dopo i quali torna la versione di prima.
const MAX_STARTS: u32 = 3;
/// Dopo un'installazione non riuscita non si riprova subito.
const AFTER_ERROR: i64 = 6 * 3600;

/// Latens è aperto da una persona su un computer (e non su un server): lì gli aggiornamenti
/// automatici sono attivi se nessuno ha scelto altro.
static DESKTOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_desktop() {
    DESKTOP.store(true, Ordering::Relaxed);
}

#[derive(Default)]
pub struct Progress {
    working: Option<String>,
    error: Option<String>,
    retry_after: i64,
}

/// Quello che l'interfaccia mostra.
#[derive(Serialize)]
pub struct UpdateView {
    version: Option<String>,
    beta: bool,
    commit: Option<String>,
    repo: String,
    /// Quando si installa da sola (Unix); `None` = non lo fa.
    at: Option<i64>,
    /// Si può installare da qui; se no si usa il terminale.
    can_install: bool,
    working: Option<String>,
    error: Option<String>,
    failed: Option<String>,
    /// La versione in uso è stata bloccata da chi pubblica.
    blocked: bool,
    /// Nodi accesi che usano la versione proposta, e nodi accesi.
    nodes: (usize, usize),
}

fn unix() -> i64 {
    now_secs() as i64
}

impl App {
    /// Aggiornamenti automatici? La scelta dell'utente o, senza, sì sui computer e no sui server.
    pub fn auto_update(&self) -> bool {
        match self.config.lock().unwrap().auto_update {
            Some(v) => v,
            None => DESKTOP.load(Ordering::Relaxed),
        }
    }

    fn update_plan(&self) -> Option<Plan> {
        let beta = self.config.lock().unwrap().beta_updates;
        self.updates.plan(update::current(), beta)
    }

    fn install_kind() -> Option<Kind> {
        Kind::detect().ok().filter(|k| k.package().is_some())
    }

    /// Si può installare senza il terminale: non un pacchetto di sistema, e cartella scrivibile.
    fn can_install() -> bool {
        Self::install_kind()
            .is_some_and(|k| !matches!(k, Kind::Deb | Kind::Rpm) && !k.needs_admin())
    }

    pub fn update_view(&self) -> UpdateView {
        let mine = update::current();
        let plan = self.update_plan();
        let p = self.update_progress.lock().unwrap();
        let can_install = plan.is_some() && Self::can_install();
        let version = plan.as_ref().map(|p| p.found.name());
        let nodes = {
            let st = self.catalog_status.lock().unwrap();
            let n = version.as_ref().and_then(|v| st.versions.get(v));
            (n.copied().unwrap_or(0), st.versions.values().sum())
        };
        UpdateView {
            beta: plan.as_ref().is_some_and(|p| p.beta),
            commit: plan.as_ref().map(|p| p.found.commit.clone()),
            repo: self.updates.trust().repo,
            at: plan
                .as_ref()
                .filter(|_| can_install && self.auto_update())
                .map(|x| x.at.max(p.retry_after)),
            version,
            can_install,
            working: p.working.clone(),
            error: p.error.clone(),
            failed: self.updates.failed(mine),
            blocked: self.updates.is_blocked(mine),
            nodes,
        }
    }

    pub(super) async fn update_loop(self: Arc<Self>) {
        self.clone().watch_health();
        *self.relay_pages.update.lock().unwrap() = self.updates.page();
        let short = if store::hurried() { 60 } else { 1 };
        let mut next_ask = std::time::Instant::now() + FIRST / short;
        let mut next_web = next_ask;
        loop {
            tokio::time::sleep(TICK / short).await;
            let t = std::time::Instant::now();
            if t >= next_ask {
                self.ask_relays().await;
                let known = [Channel::Stable, Channel::Beta]
                    .iter()
                    .any(|c| self.updates.known(*c).is_some());
                next_ask = t + jitter(if known { EVERY } else { RETRY } / short);
            }
            // Solo chi fa da relay davvero, provato da fuori: il suo indirizzo è già pubblico. Il
            // relay in ascolto non basta, lo è anche dietro un router chiuso.
            let public = *self.relay_public.borrow() == Some(true);
            if t >= next_web && public {
                if let Err(e) = self.ask_web().await {
                    println!("{}", crate::tr!("cli.app.errore", format!("{e:#}")));
                }
                next_web = t + jitter(WEB_EVERY / short);
            }
            if self.auto_update() && self.is_time() {
                let _ = self.clone().install_update().await;
            }
        }
    }

    async fn ask_web(&self) -> Result<()> {
        let page = Web::new()?.page(&self.updates.trust()).await?;
        self.take_page(page).await;
        Ok(())
    }

    async fn take_page(&self, page: store::Page) {
        self.updates.absorb(page).await;
        *self.relay_pages.update.lock().unwrap() = self.updates.page();
    }

    /// Chiede a qualche relay a caso se ha qualcosa che qui manca. Prima l'impronta: di solito è
    /// la stessa, e finisce lì.
    async fn ask_relays(&self) {
        let own = self
            .relay_id
            .get()
            .and_then(|id| crate::relay_book::parse_seed(id))
            .map(|s| s.node);
        let mut relays = self.relays.verified();
        relays.retain(|(n, _)| Some(*n) != own);
        relays::shuffle(&mut relays);
        let mut asked = 0;
        for (node, url) in relays {
            if asked >= ASK {
                break;
            }
            let Ok(addr) = relays::relay_socket(&url) else {
                continue;
            };
            let who = data::Who::Node(node);
            // Fino alla 0.3.2 questa pagina non c'è: si passa al prossimo.
            let Ok(tag) = relays::fetch_page(addr, &who, store::TAG_PATH, 64).await else {
                continue;
            };
            asked += 1;
            if tag == store::tag(&self.updates.page()).as_bytes() {
                continue;
            }
            if let Ok(raw) = relays::fetch_page(addr, &who, store::PAGE_PATH, store::MAX_PAGE).await
            {
                if let Ok(page) = store::read_page(&raw) {
                    self.take_page(page).await;
                }
            }
        }
    }

    fn is_time(&self) -> bool {
        let Some(plan) = self.update_plan() else {
            return false;
        };
        let t = unix();
        let retry = self.update_progress.lock().unwrap().retry_after;
        if t < plan.at || t < retry || !Self::can_install() {
            return false;
        }
        let downloading = self
            .downloads
            .lock()
            .unwrap()
            .iter()
            .any(|d| !matches!(d.state, DlState::Completato | DlState::Errore));
        let uploading = self.slots.status().0 > 0;
        t >= plan.at + BUSY_WAIT || !(downloading || uploading)
    }

    /// Scarica, installa e fa ripartire il programma. Anche da "Aggiorna ora".
    pub async fn install_update(self: Arc<Self>) -> Result<()> {
        let plan = self
            .update_plan()
            .context(crate::tr!("cli.update.nothing"))?;
        {
            let mut p = self.update_progress.lock().unwrap();
            if p.working.is_some() {
                return Ok(());
            }
            p.working = Some(plan.found.name());
            p.error = None;
        }
        let done = self.try_install(&plan).await;
        let mut p = self.update_progress.lock().unwrap();
        match &done {
            Ok(()) => {
                drop(p);
                self.request_restart();
            }
            Err(e) => {
                p.working = None;
                p.error = Some(format!("{e:#}"));
                p.retry_after = unix() + AFTER_ERROR;
            }
        }
        done
    }

    async fn try_install(&self, plan: &Plan) -> Result<()> {
        let kind = Self::install_kind().context(crate::tr!("cli.update.no_package"))?;
        anyhow::ensure!(Self::can_install(), crate::tr!("cli.update.need_admin"));
        let want = kind.package();
        let version = plan.found.name();
        let package = plan
            .found
            .manifest
            .packages
            .iter()
            .find(|p| Some(&p.name) == want.as_ref())
            .context(crate::tr!("cli.update.no_package"))?;
        let tmp = tempfile::tempdir()?;
        let repo = self.updates.trust().repo;
        let file = Web::new()?
            .package(&repo, &version, package, tmp.path())
            .await?;
        // Un ordine di blocco può essere arrivato nel frattempo.
        anyhow::ensure!(
            !self.updates.is_blocked(plan.found.version),
            crate::tr!("cli.update.blocked", version)
        );
        let v = version.clone();
        let replaced =
            tokio::task::spawn_blocking(move || install::install(&kind, &file, &v)).await??;
        self.updates.set_pending(Some(Pending {
            version,
            replaced,
            starts: 0,
            was_online: self.has_peers(),
        }));
        Ok(())
    }

    fn has_peers(&self) -> bool {
        self.control
            .get()
            .is_some_and(|c| c.traffic().is_some_and(|t| t.peers > 0))
    }

    /// Primo avvio dopo un aggiornamento: se il nodo rientra in rete va tutto bene. Se non ci
    /// riesce pur avendo Internet, o se il programma si chiude male più volte, torna la versione
    /// di prima.
    fn watch_health(self: Arc<Self>) {
        let Some(p) = self.updates.pending() else {
            return;
        };
        if p.version != update::name(update::current()) {
            // È già tornata quella di prima, oppure ne è stata installata un'altra a mano.
            self.updates.set_pending(None);
            return;
        }
        self.updates.count_start(false);
        if p.starts >= MAX_STARTS {
            return self.go_back(&p);
        }
        tokio::spawn(async move {
            let started = std::time::Instant::now();
            while started.elapsed() < HEALTH {
                if self.has_peers() {
                    return self.updates.set_pending(None);
                }
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
            if p.was_online && self.has_internet().await {
                self.go_back(&p);
            } else {
                self.updates.set_pending(None);
            }
        });
    }

    /// Internet funziona se almeno un relay conosciuto accetta una connessione.
    async fn has_internet(&self) -> bool {
        let mut set = tokio::task::JoinSet::new();
        for url in self.relays.current().into_iter().take(8) {
            if let Ok(addr) = relays::relay_socket(url.as_str()) {
                set.spawn(async move {
                    let c = tokio::net::TcpStream::connect(addr);
                    matches!(
                        tokio::time::timeout(Duration::from_secs(8), c).await,
                        Ok(Ok(_))
                    )
                });
            }
        }
        while let Some(r) = set.join_next().await {
            if r.unwrap_or(false) {
                return true;
            }
        }
        false
    }

    fn go_back(&self, p: &Pending) {
        // Prima si segna: se qualcosa va storto non si ricomincia da capo all'infinito.
        self.updates.set_failed(&p.version);
        println!("{}", crate::tr!("cli.update.went_back", p.version));
        match install::roll_back(&p.replaced) {
            Ok(()) => self.request_restart(),
            Err(e) => self.update_progress.lock().unwrap().error = Some(format!("{e:#}")),
        }
    }

    /// Chiusura ordinata: quell'avvio non conta tra quelli finiti male.
    pub(super) fn closed_well(&self) {
        self.updates.count_start(true);
    }

    pub fn postpone_update(&self) {
        if let Some(plan) = self.update_plan() {
            let until = plan.at.max(unix()) + 24 * 3600;
            self.updates.postpone(plan.found.version, until);
        }
    }
}

/// Un po' prima o un po' dopo, a caso: i nodi non devono chiedere tutti insieme.
fn jitter(d: Duration) -> Duration {
    let mut b = [0u8; 2];
    let _ = getrandom::fill(&mut b);
    d.mul_f64(0.75 + 0.5 * f64::from(u16::from_le_bytes(b)) / 65535.0)
}
