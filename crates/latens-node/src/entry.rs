//! Nodi di ingresso (bootstrap) imparati dalla rete.
//!
//! Un nodo senza storia entra dai nodi noti inclusi nell'app. Ma ogni nodo raggiungibile da
//! fuori può fare lo stesso servizio, anche con un IP dinamico, senza impostazioni:
//!
//! 1. il nodo interroga la propria porta dei messaggi come farebbe un nuovo arrivato: Veilid
//!    risponde solo se altri nodi l'hanno già trovata raggiungibile. Se risponde, il relay
//!    dello stesso nodo serve una **dichiarazione firmata** (`GET /latens-entry`);
//! 2. ogni nodo la legge dai relay che ha già verificato, e **rifà la prova da fuori** (chi ha
//!    l'indirizzo pubblico scritto a mano può credersi raggiungibile senza esserlo). Si ricorda solo gli ingressi che hanno risposto a lui: non c'è nessuno che decide per tutti;
//! 3. all'avvio si usano insieme qualche nodo noto e qualche ingresso imparato, a caso, dando la
//!    precedenza a quelli **anziani**: visti in servizio da tempo da questo nodo o, per chi è
//!    appena arrivato, attestati dalla maggioranza dei relay di avvio (i nodi noti). È la stessa
//!    regola della rubrica dei relay. I nuovi si usano, ma in minoranza: chi accende
//!    centinaia di nodi in un giorno non circonda chi entra.
//!
//! L'elenco condiviso è quindi quello dei relay, che già si scopre, si verifica e si passa da
//! un nodo all'altro. L'indirizzo dell'ingresso è sempre quello del relay che lo dichiara:
//! nessuno può mandare i nodi a bussare a un altro.
//!
//! **Compatibilità.** I nodi che non conoscono questa pagina la ignorano, e un relay che non
//! la serve semplicemente non è un ingresso. La firma copre i byte così come arrivano: una
//! versione futura può aggiungere campi in coda alla dichiarazione, e quelle vecchie leggono
//! i primi. [`EntryPage::endorsements`] è il posto per le garanzie di altri nodi (per esempio
//! i nodi noti che attestano di averlo provato): oggi si ignorano, e chi un giorno volesse
//! pretenderle può farlo senza cambiare il formato.

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{ensure, Context, Result};
use latens::{
    directory::wide_network,
    proto::{decode, encode, Bytes32},
};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{
    relay_tls::Who,
    relays::{fetch_page, now, relay_socket, shuffle, verify, PowIdentity},
};

/// Percorso della dichiarazione, servita dal relay.
pub const ENTRY_PATH: &str = "/latens-entry";
/// La stessa pagina, chiesta di nuovo da chi ha appena provato l'ingresso con successo: così il
/// nodo sa di essere raggiungibile davvero, e può dirlo al suo utente.
pub const ENTRY_OK_PATH: &str = "/latens-entry?ok";
/// Per quanto vale una conferma (chi ci conosce riprova ogni [`RECHECK_SECS`]).
pub const CONFIRMED_FOR: Duration = Duration::from_secs(2 * RECHECK_SECS);

const DOMAIN: &[u8] = b"latens v1 entry node";
const FILE: &str = "ingressi.json";
/// Una dichiarazione vale poco: si rifirma a ogni giro di raggiungibilità.
const MAX_AGE_SECS: u64 = 86_400;
const MAX_PAGE: usize = 8 * 1024;

/// Ingressi ricordati, in tutto e per rete larga (/16, o /32 per IPv6): chi accende
/// centinaia di nodi nello stesso posto non riempie la memoria degli altri.
const MAX_REMEMBERED: usize = 128;
const PER_WIDE: usize = 2;
/// Un ingresso che non risponde da tanto si dimentica.
const RETENTION_SECS: u64 = 7 * 86_400;
/// Ogni quanto si riprova un ingresso e si rilegge la pagina di un relay.
const RECHECK_SECS: u64 = 6 * 3600;
/// Dopo una prova fallita prima: il nodo può essersi appena acceso. I primi tentativi al giro
/// successivo, poi ogni ora (i relay di versioni vecchie non avranno mai la pagina).
const RETRY_SECS: u64 = 3600;
const QUICK_RETRIES: u32 = 3;
/// Relay interrogati per giro, e ogni quanto si fa un giro.
const PER_ROUND: usize = 16;
pub const ROUND: Duration = Duration::from_secs(10 * 60);

/// Ingressi imparati usati a un avvio (al massimo uno per rete larga), e nodi noti che si
/// usano comunque insieme a loro.
pub const LEARNED_PER_START: usize = 8;
pub const KNOWN_WITH_LEARNED: usize = 4;
/// Con meno ingressi anziani di così la rete è appena nata, e si usano tutti.
const YOUNG_NETWORK: usize = 3;

/// Ciò che la firma copre.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Declaration {
    /// Identità del relay dello stesso nodo.
    node: Bytes32,
    /// Porta (TCP e UDP) della rete dei messaggi, allo stesso indirizzo del relay.
    port: u16,
    /// Secondi Unix della firma.
    created: u64,
    // Campi nuovi solo qui in coda: le versioni vecchie ignorano i byte in più.
}

/// La pagina servita dal relay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct EntryPage {
    /// [`Declaration`] codificata.
    declaration: Vec<u8>,
    /// Firma Ed25519 di `DOMAIN` + `declaration`.
    signature: Vec<u8>,
    /// Garanzie di altri nodi, ciascuna con il suo formato. Riservato: ora vuoto e ignorato.
    endorsements: Vec<Vec<u8>>,
}

fn signed_bytes(declaration: &[u8]) -> Vec<u8> {
    [DOMAIN, declaration].concat()
}

/// La dichiarazione firmata di questo nodo.
pub fn sign_page(identity: &PowIdentity, port: u16) -> Vec<u8> {
    let declaration = encode(&Declaration {
        node: identity.public(),
        port,
        created: now(),
    });
    let signature = identity.sign(&signed_bytes(&declaration));
    encode(&EntryPage {
        declaration,
        signature,
        endorsements: Vec::new(),
    })
}

/// La porta dichiarata, se la pagina è del relay `node` e recente.
fn read_page(raw: &[u8], node: &Bytes32, t: u64) -> Option<u16> {
    let page: EntryPage = decode(raw)?;
    let d: Declaration = decode(&page.declaration)?;
    (d.node == *node
        && d.port >= crate::relays::MIN_RELAY_PORT
        && t.saturating_sub(d.created) <= MAX_AGE_SECS
        && d.created <= t + crate::relays::MAX_CLOCK_SKEW_SECS
        && verify(node, &signed_bytes(&page.declaration), &page.signature))
    .then_some(d.port)
}

/// Prova un ingresso facendo la stessa domanda di un nuovo arrivato (richiesta di bootstrap di
/// Veilid su TCP). Risponde solo un nodo che offre il servizio ed è raggiungibile.
pub async fn check_entry(addr: SocketAddr) -> Result<()> {
    let fut = async {
        let mut s = tokio::net::TcpStream::connect(addr).await?;
        // Trama TCP di Veilid: "VL", lunghezza (2 byte), contenuto.
        s.write_all(b"VL\x08\x00BOOTB02T").await?;
        let mut head = [0u8; 8];
        s.read_exact(&mut head).await?;
        ensure!(
            &head[..2] == b"VL" && &head[4..] == b"B02T",
            "non è un nodo di ingresso"
        );
        Ok(())
    };
    tokio::time::timeout(Duration::from_secs(8), fut)
        .await
        .context("nessuna risposta")?
}

/// Un ingresso che ha risposto a questo nodo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    addr: SocketAddr,
    /// Identità del relay dello stesso nodo, in esadecimale.
    node: String,
    first_ok: u64,
    last_ok: u64,
    /// Anziano all'ultima verifica (vedi [`RelayBook::standings`]).
    ///
    /// [`RelayBook::standings`]: crate::relay_book::RelayBook::standings
    #[serde(default)]
    senior: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    version: u8,
    /// Rete a cui appartengono (vedi [`network_tag`]).
    network: String,
    entries: Vec<Entry>,
}

/// La memoria degli ingressi imparati.
pub struct EntryBook {
    path: PathBuf,
    network: String,
    entries: Mutex<Vec<Entry>>,
    /// Quando riprovare ciascun relay, e prove fallite di fila (per non rileggerne la pagina a ogni giro).
    tried: Mutex<HashMap<(Bytes32, SocketAddr), (Instant, u32)>>,
}

/// Impronta della rete: basta a distinguerle, e la chiave non si copia in un altro file.
fn network_tag(key: Option<&str>) -> String {
    let h = blake3::derive_key("latens v1 entry network", key.unwrap_or("").as_bytes());
    hex(&h[..8])
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

impl EntryBook {
    /// `network_key`: la rete dei messaggi del nodo. Gli ingressi di un'altra non servono.
    pub fn load(data_dir: &Path, network_key: Option<&str>) -> Arc<Self> {
        let network = network_tag(network_key);
        let path = data_dir.join(FILE);
        let t = now();
        let mut entries = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Saved>(&b).ok())
            .filter(|s| s.version == 1 && s.network == network)
            .map(|s| s.entries)
            .unwrap_or_default();
        entries.retain(|e| usable(e, t));
        entries.truncate(MAX_REMEMBERED);
        Arc::new(Self {
            path,
            network,
            entries: Mutex::new(entries),
            tried: Mutex::default(),
        })
    }

    /// Ingressi che hanno risposto di recente.
    pub fn len(&self) -> usize {
        let t = now();
        self.entries
            .lock()
            .unwrap()
            .iter()
            .filter(|e| usable(e, t))
            .count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Ingressi da usare a questo avvio, a caso e in reti diverse, come voci per Veilid.
    pub fn pick(&self) -> Vec<String> {
        let t = now();
        let mut all = self.entries.lock().unwrap().clone();
        all.retain(|e| usable(e, t));
        shuffle(&mut all);
        // Prima gli anziani (l'ordine a caso resta dentro ogni gruppo), al massimo uno per rete.
        all.sort_by_key(|e| !e.senior);
        let mut nets = std::collections::HashSet::new();
        all.retain(|e| nets.insert(wide_network(e.addr.ip())));
        let seniors = all.iter().filter(|e| e.senior).count();
        if seniors >= YOUNG_NETWORK {
            // I nuovi al massimo un terzo di quelli usati.
            let new = LEARNED_PER_START / 3;
            let old = seniors.min(LEARNED_PER_START - new);
            let new = new.min(old / 2);
            let mut kept = all.split_off(seniors);
            all.truncate(old);
            kept.truncate(new);
            all.extend(kept);
        }
        all.into_iter()
            .take(LEARNED_PER_START)
            .flat_map(|e| [format!("tcp://{}", e.addr), format!("udp://{}", e.addr)])
            .collect()
    }

    /// Un giro: per qualche relay verificato, legge la dichiarazione e prova l'ingresso.
    /// `seniors`: per ogni relay che risponde, se è anziano.
    pub async fn round(
        &self,
        relays: Vec<(Bytes32, String)>,
        seniors: HashMap<Bytes32, bool>,
        own: Option<Bytes32>,
    ) {
        let mut due: Vec<(Bytes32, SocketAddr)> = {
            let mut tried = self.tried.lock().unwrap();
            let t = Instant::now();
            tried.retain(|_, (next, _)| *next + Duration::from_secs(RECHECK_SECS) > t);
            relays
                .into_iter()
                .filter(|(n, _)| Some(*n) != own)
                .filter_map(|(n, url)| Some((n, relay_socket(&url).ok()?)))
                .filter(|k| tried.get(k).is_none_or(|(next, _)| *next <= t))
                .collect()
        };
        shuffle(&mut due);
        due.truncate(PER_ROUND);
        let mut set = tokio::task::JoinSet::new();
        for (node, relay) in due {
            self.tried_now(node, relay, false);
            set.spawn(async move { (node, relay, probe(&node, relay).await) });
        }
        while let Some(r) = set.join_next().await {
            if let Ok((node, relay, found)) = r {
                if found.is_some() {
                    self.tried_now(node, relay, true);
                }
                let senior = seniors.get(&node).copied().unwrap_or(false);
                self.record(&node, relay.ip(), found, senior, now());
            }
        }
        self.update_seniors(&seniors);
        self.save();
    }

    fn tried_now(&self, node: Bytes32, relay: SocketAddr, ok: bool) {
        let mut tried = self.tried.lock().unwrap();
        let fails = match tried.get(&(node, relay)) {
            _ if ok => 0,
            Some((_, n)) => n + 1,
            None => 1,
        };
        let wait = match (ok, fails) {
            (true, _) => Duration::from_secs(RECHECK_SECS),
            // Un po' meno di un giro, così al prossimo è pronto.
            (false, n) if n <= QUICK_RETRIES => ROUND / 2,
            _ => Duration::from_secs(RETRY_SECS),
        };
        tried.insert((node, relay), (Instant::now() + wait, fails));
    }

    /// Registra l'esito per il relay `node` a questo indirizzo. Un ingresso già ricordato che
    /// non risponde resta fino a scadenza: può essere spento per poco.
    fn record(&self, node: &Bytes32, ip: IpAddr, port: Option<u16>, senior: bool, t: u64) {
        let id = hex(node);
        let mut v = self.entries.lock().unwrap();
        v.retain(|e| t.saturating_sub(e.last_ok) <= RETENTION_SECS);
        let Some(port) = port else { return };
        let addr = SocketAddr::new(ip, port);
        // Stesso nodo, stessa famiglia: se l'IP o la porta sono cambiati, vale quello nuovo.
        let first_ok = v
            .iter()
            .find(|e| e.node == id && e.addr.is_ipv4() == ip.is_ipv4())
            .map_or(t, |e| e.first_ok);
        v.retain(|e| !(e.node == id && e.addr.is_ipv4() == ip.is_ipv4()) && e.addr != addr);
        let wide = wide_network(ip);
        let same: Vec<&Entry> = v
            .iter()
            .filter(|e| wide_network(e.addr.ip()) == wide)
            .collect();
        // Rete piena: chi c'era prima non viene scalzato da chi arriva dopo, ma un anziano
        // prende il posto di un nuovo.
        let (net_full, full) = (same.len() >= PER_WIDE, v.len() >= MAX_REMEMBERED);
        if net_full || full {
            let out = v.iter().position(|e| {
                senior && !e.senior && (!net_full || wide_network(e.addr.ip()) == wide)
            });
            let Some(i) = out else { return };
            v.remove(i);
        }
        v.push(Entry {
            addr,
            node: id,
            first_ok,
            last_ok: t,
            senior,
        });
    }

    /// Chi è anziano cambia nel tempo. Di chi ora non risponde vale l'ultima notizia.
    fn update_seniors(&self, seniors: &HashMap<Bytes32, bool>) {
        let by_id: HashMap<String, bool> = seniors.iter().map(|(n, s)| (hex(n), *s)).collect();
        for e in self.entries.lock().unwrap().iter_mut() {
            if let Some(s) = by_id.get(&e.node) {
                e.senior = *s;
            }
        }
    }

    fn save(&self) {
        let saved = Saved {
            version: 1,
            network: self.network.clone(),
            entries: self.entries.lock().unwrap().clone(),
        };
        let Ok(data) = serde_json::to_vec_pretty(&saved) else {
            return;
        };
        let tmp = self.path.with_extension("tmp");
        if std::fs::write(&tmp, data).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }
}

fn usable(e: &Entry, t: u64) -> bool {
    t.saturating_sub(e.last_ok) <= RETENTION_SECS
        && relay_socket(&format!("http://{}", e.addr)).is_ok()
}

async fn probe(node: &Bytes32, relay: SocketAddr) -> Option<u16> {
    let raw = fetch_page(relay, &Who::Node(*node), ENTRY_PATH, MAX_PAGE)
        .await
        .ok()?;
    let port = read_page(&raw, node, now())?;
    check_entry(SocketAddr::new(relay.ip(), port)).await.ok()?;
    let _ = fetch_page(relay, &Who::Node(*node), ENTRY_OK_PATH, MAX_PAGE).await;
    Some(port)
}

/// Nodi noti da contattare a un avvio: se ci sono abbastanza ingressi imparati ne bastano
/// pochi, ma mai nessuno. Un elenco di ingressi falsi non può quindi isolare un nodo.
pub fn known_per_start(learned: usize) -> usize {
    if learned >= KNOWN_WITH_LEARNED {
        KNOWN_WITH_LEARNED
    } else {
        crate::servers::BOOTSTRAP_PER_START
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(dir: &Path) -> PowIdentity {
        PowIdentity::load_key(dir, "relay").unwrap()
    }

    #[test]
    fn dichiarazione_firmata_e_campi_futuri_ignorati() {
        let dir = tempfile::tempdir().unwrap();
        let id = identity(dir.path());
        let raw = sign_page(&id, 23023);
        let t = now();
        assert_eq!(read_page(&raw, &id.public(), t), Some(23023));
        assert_eq!(read_page(&raw, &[1; 32], t), None, "altro relay");
        assert_eq!(
            read_page(&raw, &id.public(), t + MAX_AGE_SECS + 9),
            None,
            "vecchia"
        );

        // Una versione futura: campi in più nella dichiarazione, garanzie, altri byte in coda.
        let page: EntryPage = decode(&raw).unwrap();
        let mut declaration = page.declaration.clone();
        declaration.extend_from_slice(b"campi nuovi");
        let signature = id.sign(&signed_bytes(&declaration));
        let mut future = encode(&EntryPage {
            declaration,
            signature,
            endorsements: vec![vec![1, 2, 3], vec![4; 90]],
        });
        future.extend_from_slice(b"altro");
        assert_eq!(read_page(&future, &id.public(), t), Some(23023));

        // Porta cambiata senza rifirmare.
        let mut forged = page.clone();
        let mut d: Declaration = decode(&page.declaration).unwrap();
        d.port = 4000;
        forged.declaration = encode(&d);
        assert_eq!(read_page(&encode(&forged), &id.public(), t), None);
        // Porte di sistema: nessuno deve poterci far bussare lì.
        assert_eq!(read_page(&sign_page(&id, 22), &id.public(), t), None);
    }

    #[test]
    fn memoria_con_tetto_per_rete_e_ip_dinamico() {
        let dir = tempfile::tempdir().unwrap();
        let b = EntryBook::load(dir.path(), Some("rete"));
        let t = now();
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        // Cento nodi falsi nella stessa rete: ne restano due.
        for i in 0..100u8 {
            b.record(&[i; 32], ip(&format!("45.10.{i}.7")), Some(5150), false, t);
        }
        assert_eq!(b.len(), PER_WIDE);
        b.record(&[200; 32], ip("93.40.1.2"), Some(24000), false, t);
        assert_eq!(b.len(), 3);
        // L'IP cambia: la voce si sposta, non si aggiunge.
        b.record(&[200; 32], ip("151.20.1.2"), Some(24000), false, t);
        assert_eq!(b.len(), 3);
        // Una prova fallita non cancella; una settimana di silenzio sì.
        b.record(&[200; 32], ip("151.20.1.2"), None, false, t + 3600);
        assert_eq!(b.len(), 3);
        // Uno solo per rete, due voci (TCP e UDP) ciascuno.
        let picked = b.pick();
        assert_eq!(picked.len(), 4, "{picked:?}");
        assert!(picked.contains(&"tcp://151.20.1.2:24000".to_string()));
        b.save();
        assert_eq!(EntryBook::load(dir.path(), Some("rete")).len(), 3);
        assert!(EntryBook::load(dir.path(), Some("altra")).is_empty());
        b.record(
            &[200; 32],
            ip("151.20.1.2"),
            None,
            false,
            t + RETENTION_SECS + 7200,
        );
        assert!(b.is_empty());
    }

    #[test]
    fn un_ondata_di_ingressi_nuovi_resta_in_minoranza() {
        let dir = tempfile::tempdir().unwrap();
        let b = EntryBook::load(dir.path(), None);
        let t = now();
        let ip = |a: u8, b: u8| IpAddr::from([a, b, 1, 1]);
        // Sei anziani e cento nuovi, tutti in reti diverse.
        for i in 0..6u8 {
            b.record(&[i; 32], ip(93, i), Some(5150), true, t);
        }
        for i in 0..100u8 {
            b.record(&[100 + i; 32], ip(45, i), Some(5150), false, t);
        }
        for _ in 0..50 {
            let p = b.pick();
            let new = p.iter().filter(|e| e.starts_with("tcp://45.")).count();
            let old = p.iter().filter(|e| e.starts_with("tcp://93.")).count();
            assert_eq!((old, new), (6, 2), "{p:?}");
        }
        // Un anziano entra anche dove i nuovi hanno già occupato la rete.
        b.record(
            &[210; 32],
            "45.0.9.9".parse().unwrap(),
            Some(5150),
            false,
            t,
        );
        b.record(&[211; 32], "45.0.8.8".parse().unwrap(), Some(5150), true, t);
        let v = b.entries.lock().unwrap().clone();
        assert!(v
            .iter()
            .any(|e| e.addr.ip() == "45.0.8.8".parse::<IpAddr>().unwrap()));
        // Nessun anziano (rete appena nata): si usano tutti, fino al massimo.
        b.update_seniors(&(0..=255u8).map(|i| ([i; 32], false)).collect());
        assert_eq!(b.pick().len(), 2 * LEARNED_PER_START);
    }

    #[test]
    fn i_nodi_noti_ci_sono_sempre() {
        assert_eq!(known_per_start(0), crate::servers::BOOTSTRAP_PER_START);
        assert_eq!(known_per_start(100), KNOWN_WITH_LEARNED);
        const { assert!(KNOWN_WITH_LEARNED > 0) };
    }
}
