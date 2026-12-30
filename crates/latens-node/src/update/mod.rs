//! Aggiornamenti (`docs/proposta-aggiornamenti.md`): quale versione installare e perché fidarsi.
//!
//! GitHub compila ogni versione e ne attesta il **manifesto** (nome, dimensione e SHA-256 di ogni
//! pacchetto). Per il canale stabile lo stesso manifesto, identico, ha una seconda attestazione:
//! quella delle istruzioni di promozione. Qui si controllano le attestazioni senza rete; un
//! pacchetto si installa solo se il suo SHA-256 è quello del manifesto.

pub mod fetch;
pub mod install;
pub mod orders;
pub mod store;

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sigstore_trust_root::TrustedRoot;
use sigstore_verify::{VerificationPolicy, Verifier};

/// Versione (maggiore, minore, correzione).
pub type Version = (u16, u16, u16);

const ISSUER: &str = "https://token.actions.githubusercontent.com";
/// Istruzioni che compilano una versione e istruzioni che la promuovono al canale stabile.
const RELEASE_WORKFLOW: &str = ".github/workflows/release.yml";
const PROMOTE_WORKFLOW: &str = ".github/workflows/promote.yml";
/// Un manifesto con più di questi byte non si legge nemmeno.
pub const MAX_MANIFEST: usize = 64 * 1024;

/// Di chi ci si fida: il repository e la chiave del codice di emergenza. Gli ordini di emergenza
/// possono cambiarli.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trust {
    /// "proprietario/nome": serve per gli indirizzi e per le istruzioni nel certificato.
    pub repo: String,
    /// Numero del repository su GitHub: non cambia con i rinomini e non si può riusare.
    pub repo_id: String,
    /// Chiave pubblica del codice di emergenza; None = nessun ordine accettato.
    pub emergency_key: Option<[u8; 32]>,
}

/// Chiave pubblica del codice di emergenza (30/12/2026). Le 24 parole stanno solo su carta.
const EMERGENCY_KEY: &str = "937a374eaf909f062436487e31c979125342d6c31b5252289e5c1b98b036dabe";

impl Default for Trust {
    fn default() -> Self {
        Trust {
            repo: "latens-network/latens".into(),
            repo_id: "1493102838".into(),
            emergency_key: orders::unhex(EMERGENCY_KEY),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Package {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub version: String,
    pub packages: Vec<Package>,
}

/// Quello che si scarica per un canale: il manifesto, carattere per carattere com'è stato
/// attestato, e le sue attestazioni.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Document {
    pub manifest: String,
    pub attestations: Vec<serde_json::Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Stable,
    Beta,
}

/// Una versione di cui ci si può fidare.
#[derive(Clone, Debug)]
pub struct Verified {
    pub version: Version,
    pub manifest: Manifest,
    /// Commit da cui è stata compilata.
    pub commit: String,
    /// Ora (Unix) del registro pubblico per l'attestazione che conta nel canale: la promozione
    /// per le stabili, la compilazione per quelle di prova. Chi pubblica non può retrodatarla.
    pub since: i64,
}

impl Verified {
    pub fn name(&self) -> String {
        name(self.version)
    }
}

pub fn name(v: Version) -> String {
    format!("{}.{}.{}", v.0, v.1, v.2)
}

/// Solo la forma esatta "1.2.3": niente zeri davanti, spazi o aggiunte.
pub fn parse_exact(s: &str) -> Option<Version> {
    crate::heads::parse_version(s).filter(|v| name(*v) == s)
}

/// La versione di questo programma. Nel banco di prova si può fingerne una più vecchia.
pub fn current() -> Version {
    #[cfg(feature = "diagnostica")]
    if let Some(v) = std::env::var("LATENS_FINGE_VERSIONE")
        .ok()
        .and_then(|v| parse_exact(&v))
    {
        return v;
    }
    crate::heads::app_version()
}

/// Cosa dice un'attestazione valida.
#[derive(Clone, Debug)]
pub struct Claim {
    pub repo_id: String,
    /// Istruzioni e ref: `https://github.com/<repo>/<file>@<ref>`.
    pub workflow: String,
    pub commit: String,
    pub time: i64,
}

/// Controlla che `bundle` attesti `artifact`: catena dei certificati, registro dei certificati,
/// registro pubblico, firma. Non dice ancora se chi firma è ammesso.
pub fn check_attestation(
    root: &TrustedRoot,
    artifact: sigstore_types::Artifact<'_>,
    bundle: &serde_json::Value,
) -> Result<Claim> {
    let bundle: sigstore_types::Bundle = serde_json::from_value(bundle.clone())?;
    let policy = VerificationPolicy::any_identity().require_issuer(ISSUER);
    let r = Verifier::new(root)?.verify(artifact, &bundle, &policy)?;
    ensure!(
        r.certificate_verified() && r.sct_verified() && r.tlog_verified(),
        "verifica incompleta"
    );
    let claims = &r.certificate().context("manca il certificato")?.ci_claims;
    // Solo le macchine di GitHub: su una propria, chi la controlla può cambiare il risultato.
    ensure!(
        claims.runner_environment.as_deref() == Some("github-hosted"),
        "non compilato sulle macchine di GitHub"
    );
    Ok(Claim {
        repo_id: claims
            .source_repository_identifier
            .clone()
            .unwrap_or_default(),
        workflow: r
            .identity()
            .map(|i| i.as_str().to_string())
            .unwrap_or_default(),
        commit: claims.source_repository_digest.clone().unwrap_or_default(),
        time: r
            .verified_timestamps()
            .iter()
            .max()
            .context("manca l'ora del registro")?
            .as_second(),
    })
}

/// Ref ammessi: il tag esatto della versione per la compilazione, `master` per la promozione.
/// Il banco di prova usa un ramo di prova al posto di tutti e due.
fn allowed_refs(version: &str) -> (String, String) {
    #[cfg(feature = "diagnostica")]
    if let Ok(r) = std::env::var("LATENS_REF_DI_PROVA") {
        return (r.clone(), r);
    }
    (format!("refs/tags/v{version}"), "refs/heads/master".into())
}

/// Controlla un documento per il canale chiesto. `check` controlla una singola attestazione del
/// manifesto (nei test se ne usa una finta).
pub fn verify_document(
    doc: &Document,
    channel: Channel,
    trust: &Trust,
    check: impl Fn(&[u8], &serde_json::Value) -> Result<Claim>,
) -> Result<Verified> {
    ensure!(
        doc.manifest.len() <= MAX_MANIFEST,
        "manifesto troppo grande"
    );
    let mut claims = Vec::new();
    let mut last_error = None;
    for a in doc.attestations.iter().take(4) {
        match check(doc.manifest.as_bytes(), a) {
            Ok(c) => claims.push(c),
            Err(e) => last_error = Some(e),
        }
    }
    // Si legge solo ora che almeno un'attestazione valida copre questi byte.
    if claims.is_empty() {
        return Err(last_error.unwrap_or_else(|| anyhow::anyhow!("nessuna attestazione")));
    }
    let manifest: Manifest = serde_json::from_str(&doc.manifest)?;
    ensure!(manifest.format == 1, "formato del manifesto sconosciuto");
    let version = parse_exact(&manifest.version).context("versione non valida")?;
    for p in &manifest.packages {
        ensure!(
            safe_name(&p.name) && p.sha256.len() == 64 && p.size > 0,
            "pacchetto non valido: {}",
            p.name
        );
    }
    let (release_ref, promote_ref) = allowed_refs(&manifest.version);
    let find = |workflow: &str, git_ref: &str| {
        let want = format!("https://github.com/{}/{workflow}@{git_ref}", trust.repo);
        claims
            .iter()
            .find(|c| c.repo_id == trust.repo_id && c.workflow == want)
    };
    let Some(built) = find(RELEASE_WORKFLOW, &release_ref) else {
        bail!("non viene dalla compilazione del tag v{}", manifest.version);
    };
    let since = match channel {
        Channel::Beta => built.time,
        Channel::Stable => {
            find(PROMOTE_WORKFLOW, &promote_ref)
                .context("versione non ancora promossa al canale stabile")?
                .time
        }
    };
    Ok(Verified {
        version,
        commit: built.commit.clone(),
        since,
        manifest,
    })
}

/// Un nome di file e basta: finisce in un indirizzo e in una cartella.
fn safe_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 100
        && !n.starts_with(['.', '-'])
        && n.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sigstore_types::{Artifact, Sha256Hash};

    /// Attestazione vera, prodotta da GitHub il 30/12/2026 per i pacchetti di prova.
    const REAL: &str = include_str!("../../tests/dati/attestazione-prova.json");
    const DEB: &str = "6e514530b431941f63206ffa88182a5cb3c89bd514b811335088b572cb87ec9a";

    fn root() -> TrustedRoot {
        TrustedRoot::from_embedded(sigstore_trust_root::SigstoreInstance::PublicGood).unwrap()
    }

    fn digest(hex: &str) -> Artifact<'static> {
        Artifact::from_digest(Sha256Hash::from_hex(hex).unwrap())
    }

    #[test]
    fn attestazione_vera_di_github() {
        let bundle: serde_json::Value = serde_json::from_str(REAL).unwrap();
        let c = check_attestation(&root(), digest(DEB), &bundle).unwrap();
        assert_eq!(c.repo_id, Trust::default().repo_id);
        assert_eq!(
            c.workflow,
            "https://github.com/latens-network/latens/.github/workflows/release.yml@refs/heads/prova/attestazioni"
        );
        assert_eq!(c.commit, "ba1438d25af7d386d539b27075cc6062ba414d40");
        assert_eq!(c.time, 1_798_590_267);
        // Un altro file, o un'attestazione toccata, non passa.
        let other = DEB.replacen('6', "7", 1);
        assert!(check_attestation(&root(), digest(&other), &bundle).is_err());
        for path in [
            "/dsseEnvelope/payload",
            "/dsseEnvelope/signatures/0/sig",
            "/verificationMaterial/certificate/rawBytes",
            "/verificationMaterial/tlogEntries/0/inclusionProof/rootHash",
        ] {
            let mut b = bundle.clone();
            let v = b.pointer_mut(path).unwrap_or_else(|| panic!("{path}"));
            let mut s: Vec<char> = v.as_str().unwrap().chars().collect();
            let i = s.len() / 2;
            s[i] = if s[i] == 'A' { 'B' } else { 'A' };
            *v = json!(s.into_iter().collect::<String>());
            assert!(
                check_attestation(&root(), digest(DEB), &b).is_err(),
                "{path}"
            );
        }
    }

    fn doc(version: &str, att: &[(&str, &str, &str, i64)]) -> Document {
        Document {
            manifest: json!({"format": 1, "version": version, "packages": [
                {"name": "latens_amd64.deb", "size": 5, "sha256": "a".repeat(64)}]})
            .to_string(),
            attestations: att
                .iter()
                .map(|(repo, wf, r, t)| json!({"repo": repo, "wf": wf, "ref": r, "t": t}))
                .collect(),
        }
    }

    fn fake(_: &[u8], a: &serde_json::Value) -> Result<Claim> {
        let s = |k: &str| a[k].as_str().unwrap().to_string();
        ensure!(s("wf") != "falsa", "firma falsa");
        Ok(Claim {
            repo_id: s("repo"),
            workflow: format!(
                "https://github.com/latens-network/latens/{}@{}",
                s("wf"),
                s("ref")
            ),
            commit: "c".into(),
            time: a["t"].as_i64().unwrap(),
        })
    }

    const ID: &str = "1493102838";
    const TAG: &str = "refs/tags/v0.4.0";
    const MASTER: &str = "refs/heads/master";

    fn run(d: &Document, c: Channel) -> Result<Verified> {
        verify_document(d, c, &Trust::default(), fake)
    }

    #[test]
    fn chiave_di_emergenza_valida() {
        let key = Trust::default()
            .emergency_key
            .expect("64 cifre esadecimali");
        let key = ed25519_dalek::VerifyingKey::from_bytes(&key).unwrap();
        assert!(!key.is_weak());
    }

    #[test]
    fn prova_e_stabile() {
        let built = (ID, RELEASE_WORKFLOW, TAG, 100);
        let promoted = (ID, PROMOTE_WORKFLOW, MASTER, 900);
        let beta = doc("0.4.0", &[built]);
        assert_eq!(run(&beta, Channel::Beta).unwrap().since, 100);
        // Una versione di prova non passa per stabile.
        assert!(run(&beta, Channel::Stable).is_err());
        let stable = doc("0.4.0", &[built, promoted]);
        let v = run(&stable, Channel::Stable).unwrap();
        assert_eq!((v.version, v.since), ((0, 4, 0), 900));
        // La sola promozione, senza la compilazione dal tag, non basta.
        assert!(run(&doc("0.4.0", &[promoted]), Channel::Stable).is_err());
    }

    #[test]
    fn chi_non_e_ammesso() {
        let promoted = (ID, PROMOTE_WORKFLOW, MASTER, 900);
        for bad in [
            ("999", RELEASE_WORKFLOW, TAG, 1),
            (ID, RELEASE_WORKFLOW, "refs/heads/master", 1),
            (ID, RELEASE_WORKFLOW, "refs/tags/v0.4.1", 1),
            (ID, ".github/workflows/altro.yml", TAG, 1),
            (ID, "falsa", TAG, 1),
        ] {
            assert!(
                run(&doc("0.4.0", &[bad]), Channel::Beta).is_err(),
                "{bad:?}"
            );
            assert!(
                run(&doc("0.4.0", &[bad, promoted]), Channel::Stable).is_err(),
                "{bad:?}"
            );
        }
        let built = (ID, RELEASE_WORKFLOW, TAG, 100);
        for bad in [
            ("999", PROMOTE_WORKFLOW, MASTER, 1),
            (ID, PROMOTE_WORKFLOW, "refs/heads/altro", 1),
        ] {
            assert!(
                run(&doc("0.4.0", &[built, bad]), Channel::Stable).is_err(),
                "{bad:?}"
            );
        }
        assert!(run(&doc("0.4.0", &[]), Channel::Beta).is_err());
    }

    #[test]
    fn manifesti_non_validi() {
        let built = (ID, RELEASE_WORKFLOW, TAG, 100);
        for v in ["0.4", "v0.4.0", "0.04.0", "0.4.0-beta", " 0.4.0", ""] {
            assert!(run(&doc(v, &[built]), Channel::Beta).is_err(), "{v:?}");
        }
        let mut d = doc("0.4.0", &[built]);
        d.manifest = d.manifest.replace("latens_amd64.deb", "../../etc/passwd");
        assert!(run(&d, Channel::Beta).is_err());
        assert!(!safe_name("-rf"));
        assert!(!safe_name("a b"));
        assert!(safe_name("Latens-windows-x64-setup.exe"));
    }
}
