//! Prova di fattibilità: controllare un pacchetto con l'attestazione di GitHub, senza rete.
//!
//!   attestazioni <pacchetto> <bundle.json> [--ref <prefisso>] [--radice <cartella TUF>]
//!
//! Regole: repository del progetto (numero, che non cambia con i rinomini), istruzioni
//! `release.yml`, ref ammesso (predefinito: un tag di versione), registro pubblico verificato.
use sigstore_trust_root::{SigstoreInstance, TrustedRoot};
use sigstore_tuf::{FileStore, StoreRepository, Updater};
use sigstore_verify::{VerificationPolicy, Verifier};

const ISSUER: &str = "https://token.actions.githubusercontent.com";
const REPO_ID: &str = "1493102838";
const WORKFLOW: &str = "https://github.com/latens-network/latens/.github/workflows/release.yml@";

type Res<T> = Result<T, Box<dyn std::error::Error>>;

/// Radice aggiornata da una cartella di file TUF (quelli che consegnerebbe un relay), verificata
/// a partire dalla radice compresa nel programma. Nessuna connessione.
fn root_from_dir(dir: &str, now: jiff::Timestamp) -> Res<TrustedRoot> {
    let rt = tokio::runtime::Builder::new_current_thread().build()?;
    rt.block_on(async {
        let repo = StoreRepository::new(FileStore::new(dir));
        let mut up = Updater::new(repo, include_bytes!("tuf_root.json"))?;
        up.refresh(now).await?;
        let raw = up.get_target("trusted_root.json", now).await?;
        Ok(TrustedRoot::from_json(std::str::from_utf8(&raw)?)?)
    })
}

fn check(package: &[u8], bundle: &str, want_ref: &str, repo: &str, root: &TrustedRoot) -> Res<String> {
    let bundle: sigstore_types::Bundle = serde_json::from_str(bundle)?;
    let policy = VerificationPolicy::any_identity().require_issuer(ISSUER);
    let r = Verifier::new(root)?.verify(package, &bundle, &policy)?;
    if !(r.certificate_verified() && r.sct_verified() && r.tlog_verified()) {
        return Err("verifica incompleta".into());
    }
    let c = &r.certificate().ok_or("manca il certificato")?.ci_claims;
    if c.source_repository_identifier.as_deref() != Some(repo) {
        return Err(format!("repository diverso: {:?}", c.source_repository_uri).into());
    }
    let id = r.identity().map(|i| i.as_str().to_string()).unwrap_or_default();
    let git_ref = c.source_repository_ref.clone().unwrap_or_default();
    if id != format!("{WORKFLOW}{git_ref}") {
        return Err(format!("istruzioni diverse: {id}").into());
    }
    if !git_ref.starts_with(want_ref) {
        return Err(format!("ref non ammesso: {git_ref}").into());
    }
    let when = r.verified_timestamps().iter().max().ok_or("manca l'ora del registro")?;
    Ok(format!(
        "ref {git_ref}, commit {}, ora del registro {when}",
        c.source_repository_digest.as_deref().unwrap_or("?")
    ))
}

fn main() -> Res<()> {
    let a: Vec<String> = std::env::args().collect();
    let opt = |n: &str| a.iter().position(|x| x == n).and_then(|i| a.get(i + 1)).cloned();
    let package = std::fs::read(&a[1])?;
    let bundle = std::fs::read_to_string(&a[2])?;
    let want = opt("--ref").unwrap_or("refs/tags/v".into());
    let now = jiff::Timestamp::now();
    let root = match opt("--radice") {
        Some(d) => {
            let r = root_from_dir(&d, now)?;
            println!("OK   radice aggiornata dai file locali");
            // Dopo la scadenza (7 giorni) gli stessi file non devono più passare.
            let later = now + jiff::SignedDuration::from_hours(24 * 30);
            expect_err("file della radice vecchi di 30 giorni", root_from_dir(&d, later).map(|_| String::new()));
            r
        }
        None => TrustedRoot::from_embedded(SigstoreInstance::PublicGood)?,
    };
    let t = std::time::Instant::now();
    println!("OK   {}", check(&package, &bundle, &want, REPO_ID, &root)?);
    println!("     {} MB in {} ms", package.len() / 1_000_000, t.elapsed().as_millis());
    // Quello che deve essere rifiutato.
    let mut bad = package.clone();
    let n = bad.len() / 2;
    bad[n] ^= 1;
    expect_err("un bit cambiato nel pacchetto", check(&bad, &bundle, &want, REPO_ID, &root));
    expect_err("altro repository", check(&package, &bundle, &want, "1", &root));
    expect_err("ref non ammesso", check(&package, &bundle, "refs/tags/altro", REPO_ID, &root));
    expect_err("attestazione troncata", check(&package, &bundle[..bundle.len() / 2], &want, REPO_ID, &root));
    let mut v: serde_json::Value = serde_json::from_str(&bundle)?;
    v["verificationMaterial"]["tlogEntries"] = serde_json::json!([]);
    expect_err("senza registro pubblico", check(&package, &v.to_string(), &want, REPO_ID, &root));
    Ok(())
}

fn expect_err(what: &str, r: Res<String>) {
    match r {
        Err(e) => println!("OK   rifiutato: {what} ({e})"),
        Ok(_) => {
            println!("ERRORE: accettato: {what}");
            std::process::exit(1);
        }
    }
}
