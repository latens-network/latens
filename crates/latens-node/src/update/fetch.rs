//! La parte che parla con il web: documenti dei canali e ordini da GitHub, chiavi di Sigstore dal
//! loro sito, pacchetti. La usano `latens update` e i relay, che poi distribuiscono agli altri nodi
//! quello che hanno trovato (vedi [`super::store`]); gli altri scaricano solo il pacchetto.

use super::{
    orders,
    store::{Page, TUF_ROOT},
    Document, Package, Trust,
};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use sigstore_tuf::{transport::FetchFuture, Repository, Updater};
use std::{
    collections::BTreeMap,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

const TUF_URL: &str = "https://tuf-repo-cdn.sigstore.dev";
/// Documento di un canale o elenco di ordini, al massimo.
const MAX_DOCUMENT: u64 = 128 * 1024;
/// Un pacchetto non può superare questa dimensione, qualunque cosa dica il manifesto.
const MAX_PACKAGE: u64 = 1 << 30;

pub struct Web {
    http: reqwest::Client,
}

impl Web {
    pub fn new() -> Result<Web> {
        // La stessa crittografia dei collegamenti ai relay: senza questa riga reqwest non saprebbe
        // quale libreria usare. Se è già impostata va bene quella.
        let _ = (*iroh_relay::tls::default_provider())
            .clone()
            .install_default();
        let http = reqwest::Client::builder()
            .user_agent("latens")
            .https_only(!cfg!(feature = "diagnostica"))
            .connect_timeout(Duration::from_secs(20))
            .read_timeout(Duration::from_secs(60))
            .build()?;
        Ok(Web { http })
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
        if let Ok(base) = std::env::var("LATENS_URL_PACCHETTI")
            .or_else(|_| std::env::var("LATENS_URL_AGGIORNAMENTI"))
        {
            return format!("{base}/{name}");
        }
        format!("https://github.com/{repo}/releases/download/v{version}/{name}")
    }

    /// `None` se il file non esiste.
    async fn get(&self, url: &str, max: u64) -> Result<Option<Vec<u8>>> {
        let mut r = self.http.get(url).send().await?;
        // Il deposito di Sigstore risponde 403 per un file che non c'è.
        if matches!(r.status().as_u16(), 403 | 404) {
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

    /// Tutto quello che c'è adesso. Niente è ancora controllato: lo fa chi lo riceve.
    pub async fn page(&self, trust: &Trust) -> Result<Page> {
        let read = |file: &'static str| async move {
            self.get(&Self::channel_url(&trust.repo, file), MAX_DOCUMENT)
                .await
        };
        let doc = |raw: Option<Vec<u8>>, file: &'static str| -> Result<Option<Document>> {
            raw.map(|r| serde_json::from_slice(&r).context(file))
                .transpose()
        };
        Ok(Page {
            orders: match read("orders.json").await? {
                Some(raw) => serde_json::from_slice(&raw).context("orders.json")?,
                None => vec![],
            },
            stable: doc(read("stable.json").await?, "stable.json")?,
            beta: doc(read("beta.json").await?, "beta.json")?,
            // Senza, si continua con le chiavi che si hanno.
            tuf: self.sigstore_files().await.unwrap_or_default(),
        })
    }

    /// I file con cui chiunque può controllare le chiavi di Sigstore di oggi.
    async fn sigstore_files(&self) -> Result<BTreeMap<String, String>> {
        let seen: Arc<Mutex<BTreeMap<String, String>>> = Arc::default();
        let repo = Recorder {
            http: self.http.clone(),
            seen: seen.clone(),
        };
        let now = jiff::Timestamp::now();
        let mut up = Updater::new(repo, TUF_ROOT)?;
        up.refresh(now).await?;
        up.get_target("trusted_root.json", now).await?;
        let files = seen.lock().unwrap().clone();
        Ok(files)
    }

    /// Scarica un pacchetto del manifesto in `dir` e lo restituisce solo se è quello.
    pub async fn package(
        &self,
        repo: &str,
        version: &str,
        p: &Package,
        dir: &Path,
    ) -> Result<PathBuf> {
        ensure!(p.size <= MAX_PACKAGE, "pacchetto troppo grande");
        let url = Self::package_url(repo, version, &p.name);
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
}

/// I file di Sigstore dal loro sito, ricordando quelli letti.
struct Recorder {
    http: reqwest::Client,
    seen: Arc<Mutex<BTreeMap<String, String>>>,
}

impl Recorder {
    async fn read(&self, name: String, max: u64) -> sigstore_tuf::Result<Option<Vec<u8>>> {
        let err = |e: String| sigstore_tuf::Error::transport(e);
        let web = Web {
            http: self.http.clone(),
        };
        let raw = web
            .get(&format!("{TUF_URL}/{name}"), max)
            .await
            .map_err(|e| err(e.to_string()))?;
        if let Some(raw) = &raw {
            let text = String::from_utf8(raw.clone()).map_err(|e| err(e.to_string()))?;
            self.seen.lock().unwrap().insert(name, text);
        }
        Ok(raw)
    }
}

impl Repository for Recorder {
    fn fetch_metadata<'a>(&'a self, name: &'a str, max: u64) -> FetchFuture<'a> {
        Box::pin(self.read(name.to_string(), max))
    }

    fn fetch_target<'a>(&'a self, path: &'a str, max: u64) -> FetchFuture<'a> {
        Box::pin(self.read(format!("targets/{path}"), max))
    }
}
