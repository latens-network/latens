//! Cosa si sa degli aggiornamenti: l'ultimo documento valido di ogni canale, gli ordini di emergenza
//! e le chiavi di Sigstore. È anche la pagina che un relay serve (`GET /latens-update`).
//!
//! Tutto è firmato da altri: chi lo consegna non può cambiarlo, al massimo può non consegnarlo. Per
//! questo va bene riceverlo da un relay qualsiasi.

use super::{
    check_attestation, name,
    orders::{self, Effect, Order},
    parse_exact, verify_document, Channel, Claim, Document, Trust, Verified, Version,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sigstore_trust_root::{SigstoreInstance, TrustedRoot};
use sigstore_tuf::{transport::FetchFuture, FileStore, Repository, Updater};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Mutex,
};

/// Pagina del relay e sua impronta (per non riscaricarla se non è cambiata).
pub const PAGE_PATH: &str = "/latens-update";
pub const TAG_PATH: &str = "/latens-update-tag";
/// Una pagina più lunga non si legge e non si serve.
pub const MAX_PAGE: usize = 256 * 1024;
/// Nella cartella dati.
const STATE_FILE: &str = "aggiornamenti.json";
/// Radice delle chiavi di Sigstore compresa nel programma: da qui si segue ogni cambio.
pub const TUF_ROOT: &[u8] = include_bytes!("tuf_root.json");

/// Nel banco di prova le ore possono durare un minuto.
pub fn hurried() -> bool {
    #[cfg(feature = "diagnostica")]
    if std::env::var_os("LATENS_ORE_BREVI").is_some() {
        return true;
    }
    false
}

const HOUR: i64 = 3600;
/// Attesa minima dalla promozione, e periodo in cui i nodi si distribuiscono a caso dopo.
const WAIT: i64 = 24 * HOUR;
const SPREAD: i64 = 48 * HOUR;
/// Le stesse per le correzioni urgenti e per le versioni di prova.
const WAIT_SHORT: i64 = 6 * HOUR;
const SPREAD_SHORT: i64 = 6 * HOUR;

/// Quello che gira tra i nodi.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Page {
    #[serde(default)]
    pub orders: Vec<Order>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stable: Option<Document>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beta: Option<Document>,
    /// File TUF di Sigstore: nome → testo.
    #[serde(default)]
    pub tuf: BTreeMap<String, String>,
}

/// Un aggiornamento appena installato, da tenere d'occhio.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    pub version: String,
    /// Programmi sostituiti: (dov'è quello nuovo, dov'è quello di prima).
    pub replaced: Vec<(PathBuf, PathBuf)>,
    /// Avvii finiti male, o non ancora finiti.
    pub starts: u32,
    /// Prima dell'aggiornamento il nodo era in rete.
    pub was_online: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    #[serde(flatten)]
    page: Page,
    /// A caso, una volta per nodo: decide il momento dentro il periodo di distribuzione.
    seed: Option<u32>,
    /// "Rimanda": versione e ora fino a cui aspettare.
    postponed: Option<(String, i64)>,
    pending: Option<Pending>,
    /// Versioni che qui non hanno funzionato: non si riprovano.
    failed: BTreeSet<String>,
}

type Check = dyn Fn(&TrustedRoot, &[u8], &serde_json::Value) -> Result<Claim> + Send + Sync;

pub struct Updates {
    data: PathBuf,
    base: Trust,
    check: Box<Check>,
    /// Una pagina alla volta.
    absorbing: tokio::sync::Mutex<()>,
    inner: Mutex<Inner>,
}

struct Inner {
    state: State,
    trust: Trust,
    effect: Effect,
    root: TrustedRoot,
    stable: Option<Verified>,
    beta: Option<Verified>,
    page: Vec<u8>,
}

/// Cosa fare, e quando.
#[derive(Clone, Debug)]
pub struct Plan {
    pub found: Verified,
    pub beta: bool,
    /// Ora (Unix) da cui si può installare da soli.
    pub at: i64,
}

impl Updates {
    pub fn open(data: &Path) -> Updates {
        Self::with_check(
            data,
            Trust::default(),
            Box::new(|root, bytes, bundle| {
                check_attestation(root, sigstore_types::Artifact::from_blob(bytes), bundle)
            }),
        )
    }

    fn with_check(data: &Path, base: Trust, check: Box<Check>) -> Updates {
        let mut state: State = std::fs::read(data.join(STATE_FILE))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        state.seed.get_or_insert_with(|| {
            let mut b = [0u8; 4];
            let _ = getrandom::fill(&mut b);
            u32::from_le_bytes(b)
        });
        let root = TrustedRoot::from_file(data.join("sigstore").join("trusted_root.json"))
            .or_else(|_| TrustedRoot::from_embedded(SigstoreInstance::PublicGood))
            .expect("chiavi di Sigstore comprese nel programma");
        let (trust, effect) = orders::merge(&base, &mut state.page.orders, vec![]);
        let up = Updates {
            data: data.to_path_buf(),
            base,
            check,
            absorbing: Default::default(),
            inner: Mutex::new(Inner {
                state,
                trust,
                effect,
                root,
                stable: None,
                beta: None,
                page: vec![],
            }),
        };
        up.recheck(&mut up.inner.lock().unwrap());
        up
    }

    /// Ricontrolla i documenti tenuti: valgono solo con le regole di adesso.
    fn recheck(&self, i: &mut Inner) {
        let verify = |doc: &Option<Document>, channel| {
            verify_document(doc.as_ref()?, channel, &i.trust, |b, a| {
                (self.check)(&i.root, b, a)
            })
            .ok()
        };
        let (stable, beta) = (
            verify(&i.state.page.stable, Channel::Stable),
            verify(&i.state.page.beta, Channel::Beta),
        );
        if stable.is_none() {
            i.state.page.stable = None;
        }
        if beta.is_none() {
            i.state.page.beta = None;
        }
        (i.stable, i.beta) = (stable, beta);
        i.page = serde_json::to_vec(&i.state.page).unwrap_or_default();
        let p = &i.state.page;
        // Niente da dire: nessuna pagina, e il nodo richiede più spesso.
        let nothing = p.orders.is_empty() && p.stable.is_none() && p.beta.is_none();
        if (nothing && p.tuf.is_empty()) || i.page.len() > MAX_PAGE {
            i.page.clear();
        }
    }

    /// Prende da una pagina ricevuta quello che è valido e più recente di ciò che si sa già.
    /// Restituisce gli errori dei documenti rifiutati: a chi la manda non si dice niente.
    pub async fn absorb(&self, page: Page) -> Vec<(Channel, anyhow::Error)> {
        let _one = self.absorbing.lock().await;
        // Prima le chiavi di Sigstore: servono a controllare il resto.
        let newer =
            tuf_version(&page.tuf) > tuf_version(&self.inner.lock().unwrap().state.page.tuf);
        let root = if newer {
            self.refresh_root(&page.tuf).await.ok()
        } else {
            None
        };
        let mut errors = Vec::new();
        let mut i = self.inner.lock().unwrap();
        if let Some(root) = root {
            i.root = root;
            i.state.page.tuf = page.tuf;
        }
        (i.trust, i.effect) = orders::merge(&self.base, &mut i.state.page.orders, page.orders);
        for (channel, doc) in [(Channel::Stable, page.stable), (Channel::Beta, page.beta)] {
            let Some(doc) = doc else { continue };
            let held = match channel {
                Channel::Stable => i.stable.as_ref(),
                Channel::Beta => i.beta.as_ref(),
            }
            .map(|v| v.version);
            // Un documento già noto, o più vecchio, non serve nemmeno controllarlo.
            let claimed = serde_json::from_str::<super::Manifest>(&doc.manifest)
                .ok()
                .and_then(|m| parse_exact(&m.version));
            if held.is_some() && claimed <= held {
                continue;
            }
            let r = verify_document(&doc, channel, &i.trust, |b, a| (self.check)(&i.root, b, a));
            match r {
                Ok(_) if channel == Channel::Stable => i.state.page.stable = Some(doc),
                Ok(_) => i.state.page.beta = Some(doc),
                Err(e) => errors.push((channel, e)),
            }
        }
        self.recheck(&mut i);
        self.save(&i.state);
        errors
    }

    /// Le chiavi di Sigstore dai file ricevuti, seguendo la catena di firme dalla radice compresa
    /// nel programma. File vecchi, scaduti o toccati non passano.
    async fn refresh_root(&self, files: &BTreeMap<String, String>) -> Result<TrustedRoot> {
        ensure!(files.len() <= 40, "troppi file");
        let dir = self.data.join("sigstore");
        let now = jiff::Timestamp::now();
        let mut up = Updater::new(Files(files.clone()), TUF_ROOT)?.with_store(FileStore::new(&dir));
        up.refresh(now).await?;
        let raw = String::from_utf8(up.get_target("trusted_root.json", now).await?)?;
        let root = TrustedRoot::from_json(&raw)?;
        let _ = std::fs::write(dir.join("trusted_root.json"), &raw);
        self.keep_owner(&dir);
        Ok(root)
    }

    pub fn trust(&self) -> Trust {
        self.inner.lock().unwrap().trust.clone()
    }

    /// La pagina da servire (vuota = niente da servire).
    pub fn page(&self) -> Vec<u8> {
        self.inner.lock().unwrap().page.clone()
    }

    pub fn known(&self, channel: Channel) -> Option<Verified> {
        let i = self.inner.lock().unwrap();
        match channel {
            Channel::Stable => i.stable.clone(),
            Channel::Beta => i.beta.clone(),
        }
    }

    pub fn is_blocked(&self, v: Version) -> bool {
        self.inner.lock().unwrap().effect.blocked.contains(&v)
    }

    /// L'aggiornamento da proporre a chi ha la versione `mine`, se ce n'è uno.
    pub fn plan(&self, mine: Version, beta: bool) -> Option<Plan> {
        let i = self.inner.lock().unwrap();
        let ok = |v: &&Verified| {
            v.version > mine
                && !i.effect.blocked.contains(&v.version)
                && !i.state.failed.contains(&v.name())
        };
        let stable = i.stable.as_ref().filter(ok);
        let test = i.beta.as_ref().filter(ok).filter(|_| beta);
        // A parità di versione vale la stabile.
        let (found, beta) = match (stable, test) {
            (Some(s), Some(t)) if t.version > s.version => (t, true),
            (Some(s), _) => (s, false),
            (None, Some(t)) => (t, true),
            (None, None) => return None,
        };
        let short = beta || i.effect.hurry.contains(&found.version);
        let (wait, spread) = if short {
            (WAIT_SHORT, SPREAD_SHORT)
        } else {
            (WAIT, SPREAD)
        };
        let (wait, spread) = if hurried() {
            (wait / 60, spread / 60)
        } else {
            (wait, spread)
        };
        // Diverso per ogni versione: nessuno resta sempre tra i primi o tra gli ultimi.
        let h = blake3::derive_key(
            "latens 2026-12 update moment",
            format!("{}|{}", i.state.seed.unwrap_or(0), found.name()).as_bytes(),
        );
        let r = u32::from_le_bytes([h[0], h[1], h[2], h[3]]) as i64;
        let mut at = found.since + wait + ((r * spread) >> 32);
        if let Some((v, until)) = &i.state.postponed {
            if *v == found.name() {
                at = at.max(*until);
            }
        }
        Some(Plan {
            found: found.clone(),
            beta,
            at,
        })
    }

    /// La versione da dichiarare agli altri nel campo di sempre: di una versione di prova si dice
    /// l'ultima stabile, perché fino alla 0.3.2 pochi nodi di prova farebbero comparire a tutti
    /// l'avviso di aggiornare.
    pub fn declared(&self, mine: Version) -> Version {
        let i = self.inner.lock().unwrap();
        let testing = i.beta.as_ref().is_some_and(|b| b.version == mine);
        match &i.stable {
            Some(s) if s.version >= mine => mine,
            Some(s) if testing => s.version,
            // Nessuna versione è ancora stata promossa: l'ultima prima dei canali.
            None if testing => (0, 3, 2),
            _ => mine,
        }
    }

    pub fn postpone(&self, version: Version, until: i64) {
        self.change(|s| s.postponed = Some((name(version), until)));
    }

    pub fn pending(&self) -> Option<Pending> {
        self.inner.lock().unwrap().state.pending.clone()
    }

    pub fn set_pending(&self, p: Option<Pending>) {
        self.change(|s| s.pending = p);
    }

    /// Conta un avvio (+1), o un avvio finito bene (-1), della versione tenuta d'occhio.
    pub fn count_start(&self, good: bool) {
        self.change(|s| {
            if let Some(p) = &mut s.pending {
                p.starts = if good {
                    p.starts.saturating_sub(1)
                } else {
                    p.starts + 1
                };
            }
        });
    }

    pub fn set_failed(&self, version: &str) {
        self.change(|s| {
            s.pending = None;
            s.failed.insert(version.into());
        });
    }

    /// L'ultima versione che qui non ha funzionato, se è più nuova di quella in uso.
    pub fn failed(&self, mine: Version) -> Option<String> {
        let i = self.inner.lock().unwrap();
        let last = i.state.failed.iter().filter_map(|v| parse_exact(v)).max()?;
        (last > mine).then(|| name(last))
    }

    fn change(&self, f: impl FnOnce(&mut State)) {
        let mut i = self.inner.lock().unwrap();
        f(&mut i.state);
        self.save(&i.state);
    }

    /// Se non si può scrivere (un utente qualsiasi sul nodo del servizio) vale lo stesso per questa
    /// volta.
    fn save(&self, s: &State) {
        let path = self.data.join(STATE_FILE);
        let tmp = self.data.join(format!("{STATE_FILE}.nuovo"));
        let Ok(raw) = serde_json::to_vec(s) else {
            return;
        };
        if std::fs::create_dir_all(&self.data).is_ok() && std::fs::write(&tmp, raw).is_ok() {
            self.keep_owner(&tmp);
            let _ = std::fs::rename(&tmp, &path);
        }
    }

    /// Con `sudo latens update` i file nella cartella del servizio devono restare del servizio.
    fn keep_owner(&self, path: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{lchown, MetadataExt};
            let Ok(owner) = std::fs::metadata(&self.data) else {
                return;
            };
            let mut todo = vec![path.to_path_buf()];
            while let Some(p) = todo.pop() {
                let _ = lchown(&p, Some(owner.uid()), Some(owner.gid()));
                if std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir()) {
                    let inside = std::fs::read_dir(&p).into_iter().flatten().flatten();
                    todo.extend(inside.map(|e| e.path()));
                }
            }
        }
        #[cfg(not(unix))]
        let _ = path;
    }
}

/// Impronta di una pagina.
pub fn tag(page: &[u8]) -> String {
    orders::hex(&blake3::hash(page).as_bytes()[..8])
}

/// Numero dell'ultimo aggiornamento delle chiavi di Sigstore (cresce ogni pochi giorni).
fn tuf_version(files: &BTreeMap<String, String>) -> u64 {
    files
        .get("timestamp.json")
        .and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok())
        .and_then(|v| v["signed"]["version"].as_u64())
        .unwrap_or(0)
}

/// File TUF già in memoria.
struct Files(BTreeMap<String, String>);

impl Files {
    fn read(&self, name: &str, max: u64) -> sigstore_tuf::Result<Option<Vec<u8>>> {
        match self.0.get(name) {
            Some(t) if t.len() as u64 > max => Err(sigstore_tuf::Error::transport(name)),
            other => Ok(other.map(|t| t.clone().into_bytes())),
        }
    }
}

impl Repository for Files {
    fn fetch_metadata<'a>(&'a self, name: &'a str, max: u64) -> FetchFuture<'a> {
        let r = self.read(name, max);
        Box::pin(async move { r })
    }

    fn fetch_target<'a>(&'a self, path: &'a str, max: u64) -> FetchFuture<'a> {
        let r = self.read(&format!("targets/{path}"), max);
        Box::pin(async move { r })
    }
}

pub fn read_page(raw: &[u8]) -> Result<Page> {
    ensure!(raw.len() <= MAX_PAGE, "pagina troppo grande");
    serde_json::from_slice(raw).context("pagina degli aggiornamenti")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use serde_json::json;

    const T0: i64 = 1_800_000_000;

    fn doc(version: &str, promoted: Option<i64>) -> Document {
        let mut a =
            vec![json!({"wf": "release.yml", "ref": format!("refs/tags/v{version}"), "t": T0})];
        if let Some(t) = promoted {
            a.push(json!({"wf": "promote.yml", "ref": "refs/heads/master", "t": t}));
        }
        Document {
            manifest: json!({"format": 1, "version": version, "packages": []}).to_string(),
            attestations: a,
        }
    }

    fn page(stable: Option<Document>, beta: Option<Document>, orders: Vec<Order>) -> Page {
        Page {
            orders,
            stable,
            beta,
            tuf: BTreeMap::new(),
        }
    }

    fn open(dir: &Path, key: &SigningKey) -> Updates {
        let base = Trust {
            emergency_key: Some(key.verifying_key().to_bytes()),
            ..Trust::default()
        };
        Updates::with_check(
            dir,
            base,
            Box::new(|_, _, a| {
                let s = |k: &str| a[k].as_str().unwrap_or_default().to_string();
                ensure!(!s("wf").is_empty(), "firma falsa");
                Ok(Claim {
                    repo_id: "1493102838".into(),
                    workflow: format!(
                        "https://github.com/latens-network/latens/.github/workflows/{}@{}",
                        s("wf"),
                        s("ref")
                    ),
                    commit: "c".into(),
                    time: a["t"].as_i64().unwrap_or(0),
                })
            }),
        )
    }

    const MINE: Version = (0, 4, 0);

    #[tokio::test]
    async fn canali_e_attese() {
        let (d, k) = (
            tempfile::tempdir().unwrap(),
            SigningKey::from_bytes(&[1; 32]),
        );
        let up = open(d.path(), &k);
        assert!(up.plan(MINE, true).is_none());
        assert!(up.page().is_empty());
        let promoted = T0 + 8 * 24 * HOUR;
        let p = page(
            Some(doc("0.4.1", Some(promoted))),
            Some(doc("0.5.0", None)),
            vec![],
        );
        assert!(up.absorb(p).await.is_empty());
        let stable = up.plan(MINE, false).unwrap();
        assert_eq!((stable.found.version, stable.beta), ((0, 4, 1), false));
        assert!((promoted + WAIT..promoted + WAIT + SPREAD).contains(&stable.at));
        let test = up.plan(MINE, true).unwrap();
        assert_eq!((test.found.version, test.beta), ((0, 5, 0), true));
        assert!((T0 + WAIT_SHORT..T0 + WAIT_SHORT + SPREAD_SHORT).contains(&test.at));
        // Il momento non cambia riaprendo; "Rimanda" lo sposta, solo per quella versione.
        let up = open(d.path(), &k);
        assert_eq!(up.plan(MINE, false).unwrap().at, stable.at);
        up.postpone((0, 4, 1), stable.at + 99);
        assert_eq!(up.plan(MINE, false).unwrap().at, stable.at + 99);
        assert_eq!(up.plan(MINE, true).unwrap().at, test.at);
        // Chi ha già quella versione, o una fallita qui, non se la vede riproporre.
        assert!(up.plan((0, 4, 1), false).is_none());
        up.set_failed("0.5.0");
        assert_eq!(up.plan(MINE, true).unwrap().found.version, (0, 4, 1));
        assert_eq!(up.failed(MINE).as_deref(), Some("0.5.0"));
        assert_eq!(up.failed((0, 5, 0)), None);
    }

    #[tokio::test]
    async fn i_nodi_si_distribuiscono() {
        let k = SigningKey::from_bytes(&[1; 32]);
        let mut first = 0;
        for _ in 0..60 {
            let d = tempfile::tempdir().unwrap();
            let up = open(d.path(), &k);
            up.absorb(page(Some(doc("0.4.1", Some(T0))), None, vec![]))
                .await;
            if up.plan(MINE, false).unwrap().at < T0 + WAIT + SPREAD / 2 {
                first += 1;
            }
        }
        assert!((12..=48).contains(&first), "{first}");
    }

    #[tokio::test]
    async fn pagine_ostili() {
        let (d, k) = (
            tempfile::tempdir().unwrap(),
            SigningKey::from_bytes(&[1; 32]),
        );
        let up = open(d.path(), &k);
        up.absorb(page(Some(doc("0.4.1", Some(T0))), None, vec![]))
            .await;
        let good = up.page();
        // Più vecchio: ignorato. Non promosso sul canale stabile, o firma falsa: rifiutato.
        assert!(up
            .absorb(page(Some(doc("0.4.0", Some(T0))), None, vec![]))
            .await
            .is_empty());
        assert_eq!(
            up.absorb(page(Some(doc("0.9.0", None)), None, vec![]))
                .await
                .len(),
            1
        );
        let mut forged = doc("0.9.0", Some(T0));
        forged.attestations = vec![json!({}), json!({})];
        assert_eq!(up.absorb(page(Some(forged), None, vec![])).await.len(), 1);
        // File di Sigstore inventati, con un numero altissimo.
        let mut p = page(None, None, vec![]);
        p.tuf.insert(
            "timestamp.json".into(),
            r#"{"signed":{"version":99999}}"#.into(),
        );
        up.absorb(p).await;
        // Niente di tutto questo si ripete agli altri.
        assert_eq!(up.page(), good);
        assert_eq!(up.known(Channel::Stable).unwrap().version, (0, 4, 1));
        assert!(read_page(b"non json").is_err());
        assert!(read_page(b"{}").is_ok());
    }

    #[tokio::test]
    async fn ordini_di_emergenza() {
        let (d, k) = (
            tempfile::tempdir().unwrap(),
            SigningKey::from_bytes(&[1; 32]),
        );
        let up = open(d.path(), &k);
        let hurry = Order::sign(&k, 5, "hurry", "0.4.1").unwrap();
        up.absorb(page(Some(doc("0.4.1", Some(T0))), None, vec![hurry]))
            .await;
        let at = up.plan(MINE, false).unwrap().at;
        assert!((T0 + WAIT_SHORT..T0 + WAIT_SHORT + SPREAD_SHORT).contains(&at));
        let block = Order::sign(&k, 6, "block", "0.4.1").unwrap();
        up.absorb(page(None, None, vec![block])).await;
        assert!(up.plan(MINE, false).is_none());
        assert!(up.is_blocked((0, 4, 1)));
        // Il progetto si sposta: i documenti del repository di prima non valgono più.
        let mv = Order::sign(&k, 7, "repo", "altri/latens#42").unwrap();
        up.absorb(page(None, None, vec![mv])).await;
        assert!(up.known(Channel::Stable).is_none());
        // Dopo un riavvio è ancora così.
        let up = open(d.path(), &k);
        assert!(up.is_blocked((0, 4, 1)));
        assert_eq!(up.trust().repo, "altri/latens");
    }

    #[tokio::test]
    async fn versione_dichiarata() {
        let (d, k) = (
            tempfile::tempdir().unwrap(),
            SigningKey::from_bytes(&[1; 32]),
        );
        let up = open(d.path(), &k);
        assert_eq!(up.declared((0, 4, 0)), (0, 4, 0));
        up.absorb(page(None, Some(doc("0.4.0", None)), vec![]))
            .await;
        assert_eq!(
            up.declared((0, 4, 0)),
            (0, 3, 2),
            "prima di ogni promozione"
        );
        up.absorb(page(
            Some(doc("0.4.0", Some(T0))),
            Some(doc("0.4.1", None)),
            vec![],
        ))
        .await;
        assert_eq!(up.declared((0, 4, 1)), (0, 4, 0), "di prova");
        assert_eq!(up.declared((0, 4, 0)), (0, 4, 0));
        assert_eq!(up.declared((0, 3, 9)), (0, 3, 9));
    }

    #[test]
    fn avvii_contati() {
        let (d, k) = (
            tempfile::tempdir().unwrap(),
            SigningKey::from_bytes(&[1; 32]),
        );
        let up = open(d.path(), &k);
        up.count_start(false);
        assert_eq!(up.pending(), None);
        up.set_pending(Some(Pending {
            version: "0.4.1".into(),
            replaced: vec![],
            starts: 0,
            was_online: true,
        }));
        up.count_start(false);
        up.count_start(false);
        up.count_start(true);
        assert_eq!(open(d.path(), &k).pending().unwrap().starts, 1);
    }
}
