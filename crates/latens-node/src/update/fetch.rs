//! Cosa c'è di nuovo: legge il documento del canale e gli ordini di emergenza, aggiorna le chiavi
//! di Sigstore, scarica un pacchetto. Per ora da GitHub; in seguito anche dai relay.

use super::{
    check_attestation,
    orders::{self, Effect, Order},
    verify_document, Channel, Document, Package, Trust, Verified,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sigstore_trust_root::{SigstoreInstance, TrustedRoot};
use sigstore_tuf::{transport::FetchFuture, FileStore, Repository, Updater};
use std::{
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

const TUF_URL: &str = "https://tuf-repo-cdn.sigstore.dev";
/// Radice delle chiavi di Sigstore compresa nel programma: da qui si segue ogni cambio.
const TUF_ROOT: &[u8] = include_bytes!("tuf_root.json");
/// Documento di un canale o elenco di ordini, al massimo.
const MAX_DOCUMENT: u64 = 512 * 1024;
/// Un pacchetto non può superare questa dimensione, qualunque cosa dica il manifesto.
const MAX_PACKAGE: u64 = 1 << 30;
/// Nella cartella dati: gli ordini di emergenza già visti.
const STATE_FILE: &str = "aggiornamenti.json";

#[derive(Default, Serialize, Deserialize)]
struct State {
    #[serde(default)]
    orders: Vec<Order>,
}

pub struct News {
    /// La versione pubblicata nel canale, più nuova o no di questa.
    pub found: Verified,
    pub effect: Effect,
    pub trust: Trust,
}

pub struct Client {
    http: reqwest::Client,
    data: PathBuf,
    trust: Trust,
}

impl Client {
    pub fn new(data: &Path) -> Result<Client> {
        // La stessa crittografia dei collegamenti ai relay: senza questa riga reqwest non saprebbe quale
        // libreria di crittografia usare. Se è già impostata va bene quella.
        let _ = (*iroh_relay::tls::default_provider())
            .clone()
            .install_default();
        let http = reqwest::Client::builder()
            .user_agent("latens")
            .https_only(!cfg!(feature = "diagnostica"))
            .connect_timeout(Duration::from_secs(20))
            .read_timeout(Duration::from_secs(60))
            .build()?;
        Ok(Client {
            http,
            data: data.to_path_buf(),
            trust: Trust::default(),
        })
    }

    /// Dove stanno i documenti dei canali: il ramo `updates` del repository.
    fn channel_url(repo: &str, file: &str) -> String {
        #[cfg(feature = "diagnostica")]
        if let Ok(base) = std::env::var("LATENS_URL_AGGIORNAMENTI") {
            return format!("{base}/{file}");
        }
        format!("https://raw.githubusercontent.com/{repo}/updates/{file}")
    }

    fn package_url(repo: &str, version: &str, name: &str) -> String {
        #[cfg(feature = "diagnostica")]
        if let Ok(base) = std::env::var("LATENS_URL_AGGIORNAMENTI") {
            return format!("{base}/{name}");
        }
        format!("https://github.com/{repo}/releases/download/v{version}/{name}")
    }

    /// `None` se il file non esiste.
    async fn get(&self, url: &str, max: u64) -> Result<Option<Vec<u8>>> {
        let mut r = self.http.get(url).send().await?;
        if r.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        r.error_for_status_ref()?;
        let mut out = Vec::new();
        while let Some(chunk) = r.chunk().await? {
            ensure!(
                (out.len() + chunk.len()) as u64 <= max,
                "risposta troppo grande"
            );
            out.extend_from_slice(&chunk);
        }
        Ok(Some(out))
    }

    pub async fn news(&self, channel: Channel) -> Result<Option<News>> {
        let mut state = self.load_state();
        // Con il repository di sempre, o quello deciso da un ordine già conosciuto.
        let (mut trust, _) = orders::merge(&self.trust, &mut state.orders, vec![]);
        let mut effect;
        let mut hops = 0;
        loop {
            let received = match self
                .get(&Self::channel_url(&trust.repo, "orders.json"), MAX_DOCUMENT)
                .await?
            {
                Some(raw) => serde_json::from_slice(&raw).context("orders.json")?,
                None => vec![],
            };
            let before = trust.repo.clone();
            (trust, effect) = orders::merge(&self.trust, &mut state.orders, received);
            hops += 1;
            // Il progetto si è spostato: gli ordini vanno riletti anche nel posto nuovo.
            if trust.repo == before || hops >= 4 {
                break;
            }
        }
        self.save_state(&state);
        let file = match channel {
            Channel::Stable => "stable.json",
            Channel::Beta => "beta.json",
        };
        let Some(raw) = self
            .get(&Self::channel_url(&trust.repo, file), MAX_DOCUMENT)
            .await?
        else {
            return Ok(None);
        };
        let doc: Document = serde_json::from_slice(&raw).context(file)?;
        let root = self.sigstore_root().await?;
        let found = verify_document(&doc, channel, &trust, |bytes, bundle| {
            check_attestation(&root, sigstore_types::Artifact::from_blob(bytes), bundle)
        })
        .map_err(|e| anyhow::anyhow!(crate::tr!("cli.update.not_verified", format!("{e:#}"))))?;
        Ok(Some(News {
            found,
            effect,
            trust,
        }))
    }

    /// Scarica un pacchetto del manifesto in `dir` e lo restituisce solo se è quello.
    pub async fn package(&self, news: &News, p: &Package, dir: &Path) -> Result<PathBuf> {
        ensure!(p.size <= MAX_PACKAGE, "pacchetto troppo grande");
        let url = Self::package_url(&news.trust.repo, &news.found.manifest.version, &p.name);
        let path = dir.join(&p.name);
        let mut r = self.http.get(&url).send().await?.error_for_status()?;
        let mut file = std::fs::File::create_new(&path)?;
        let (mut hash, mut size) = (Sha256::new(), 0u64);
        while let Some(chunk) = r.chunk().await? {
            size += chunk.len() as u64;
            if size > p.size {
                break;
            }
            hash.update(&chunk);
            file.write_all(&chunk)?;
        }
        file.sync_all()?;
        if size != p.size || orders::hex(&hash.finalize()) != p.sha256 {
            let _ = std::fs::remove_file(&path);
            anyhow::bail!(crate::tr!("cli.update.bad_package"));
        }
        Ok(path)
    }

    /// Le chiavi di Sigstore: quelle di oggi se si riesce a leggerle, altrimenti le ultime viste,
    /// altrimenti quelle comprese nel programma.
    async fn sigstore_root(&self) -> Result<TrustedRoot> {
        let dir = self.data.join("sigstore");
        let last = dir.join("trusted_root.json");
        match self.refresh(&dir).await {
            Ok(raw) => {
                let root = TrustedRoot::from_json(&raw)?;
                let _ = std::fs::write(&last, &raw);
                self.keep_owner(&dir);
                Ok(root)
            }
            Err(_) => Ok(match TrustedRoot::from_file(&last) {
                Ok(root) => root,
                Err(_) => TrustedRoot::from_embedded(SigstoreInstance::PublicGood)?,
            }),
        }
    }

    async fn refresh(&self, dir: &Path) -> Result<String> {
        let now = jiff::Timestamp::now();
        let web = Web {
            http: self.http.clone(),
        };
        let mut up = Updater::new(web, TUF_ROOT)?.with_store(FileStore::new(dir));
        up.refresh(now).await?;
        Ok(String::from_utf8(
            up.get_target("trusted_root.json", now).await?,
        )?)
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
                    todo.extend(
                        std::fs::read_dir(&p)
                            .into_iter()
                            .flatten()
                            .flatten()
                            .map(|e| e.path()),
                    );
                }
            }
        }
        #[cfg(not(unix))]
        let _ = path;
    }

    fn load_state(&self) -> State {
        std::fs::read(self.data.join(STATE_FILE))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Se non si può scrivere (un utente qualsiasi sul nodo del servizio) gli ordini valgono lo
    /// stesso per questa volta.
    fn save_state(&self, s: &State) {
        if s.orders.is_empty() {
            return;
        }
        let path = self.data.join(STATE_FILE);
        let tmp = self.data.join(format!("{STATE_FILE}.nuovo"));
        let Ok(raw) = serde_json::to_vec_pretty(s) else {
            return;
        };
        if std::fs::create_dir_all(&self.data).is_ok() && std::fs::write(&tmp, raw).is_ok() {
            self.keep_owner(&tmp);
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

/// I file delle chiavi di Sigstore, dal loro sito.
struct Web {
    http: reqwest::Client,
}

impl Web {
    async fn read(&self, name: &str, max: u64) -> sigstore_tuf::Result<Option<Vec<u8>>> {
        let err = |e: reqwest::Error| sigstore_tuf::Error::transport(e.to_string());
        let mut r = self
            .http
            .get(format!("{TUF_URL}/{name}"))
            .send()
            .await
            .map_err(err)?;
        // Il deposito risponde 403 o 404 per un file che non c'è.
        if matches!(r.status().as_u16(), 403 | 404) {
            return Ok(None);
        }
        r.error_for_status_ref().map_err(err)?;
        let mut out = Vec::new();
        while let Some(chunk) = r.chunk().await.map_err(err)? {
            if (out.len() + chunk.len()) as u64 > max {
                return Err(sigstore_tuf::Error::transport(format!(
                    "{name}: troppo grande"
                )));
            }
            out.extend_from_slice(&chunk);
        }
        Ok(Some(out))
    }
}

impl Repository for Web {
    fn fetch_metadata<'a>(&'a self, name: &'a str, max: u64) -> FetchFuture<'a> {
        Box::pin(self.read(name, max))
    }

    fn fetch_target<'a>(&'a self, path: &'a str, max: u64) -> FetchFuture<'a> {
        Box::pin(async move { self.read(&format!("targets/{path}"), max).await })
    }
}
