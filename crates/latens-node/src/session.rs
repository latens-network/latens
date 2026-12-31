//! La trattativa tra richiedente (A) e fornitori (B), e i trasferimenti che ne seguono.
//!
//! Fase 2: A scarica pezzi diversi da più fornitori in parallelo, ognuno sul proprio relay
//! estratto. Se un fornitore sparisce i suoi pezzi tornano in coda; se non resta nessuno,
//! A ripubblica la richiesta. I pezzi già scaricati restano nello store: un nuovo avvio
//! riprende da quelli mancanti.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{anyhow, bail, Context, Result};
use iroh::endpoint::Connection;
use iroh::{protocol::Router, EndpointAddr, EndpointId, RelayUrl, SecretKey, TransportAddr};
use iroh_blobs::{
    api::Store,
    format::collection::Collection,
    hashseq::HashSeq,
    protocol::{ChunkRanges, GetRequest},
    Hash,
};
use latens::catalog::ContentKind;
#[allow(unused_imports)]
use latens::credits::MIN_RELAYS_TO_SPEND;
use latens::{
    directory::{acceptable, intersect},
    proto::{
        commit, decode, encode, open, pair_context, rank_relays, seal, table_keys, Bytes32, Call,
        OfferId, Reply, Request, Role, SessionId, MAX_RELAY_ATTEMPTS, PARTIAL_VERSION, SWITCH_CODE,
        VERSION,
    },
};
use tokio::task::JoinSet;

use crate::{
    control::{Control, IncomingCall, Scope},
    credits::{decode_token, encode_token, UploadSlots, Wallet},
    data::{new_secret, random32, relay_only_endpoint, GatedBlobs, ServeOutcome},
    pieces::{load_layout, PieceMap, Pieces, SharedMap},
    relays::RelayBook,
};

/// Quanto il richiedente aspetta un'offerta prima di ripubblicare la richiesta.
/// I primi giri sono corti: una richiesta nuova in un'altra casella si propaga prima di una
/// vecchia che i fornitori non hanno ancora visto.
fn offer_timeout(round: usize) -> Duration {
    Duration::from_secs(if round <= 2 { 30 } else { 90 })
}
/// Una richiesta vale finché il richiedente può aspettarla: dopo viene ignorata.
const REQUEST_MAX_AGE: Duration = Duration::from_secs(180);
/// Durata massima di un trasferimento lato fornitore.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(3 * 60 * 60);
/// Quanto il fornitore aspetta il richiedente su un relay prima di passare al successivo.
const CONNECT_WAIT: Duration = Duration::from_secs(45);
/// Quanto il richiedente cerca il fornitore sul relay estratto.
const PEER_WAIT: Duration = Duration::from_secs(60);
/// Il fornitore segue una richiesta di cambio solo dopo questo tempo dalla connessione: un
/// richiedente onesto cambia quando un pezzo resta fermo ([`PIECE_STALL`]), uno che vuole solo
/// portarlo su altri relay lo chiede subito.
const MIN_BEFORE_SWITCH: Duration = Duration::from_secs(30);
/// Quanto un'offerta accettata può restare senza rivelazione.
const REVEAL_WAIT: Duration = Duration::from_secs(30);
/// Offerte accettate oltre i posti liberi, e offerte in coda, al massimo: chi offre senza poi
/// presentarsi non deve chiudere la porta agli altri.
const SPARE_OFFERS: usize = 8;
const MAX_QUEUED_OFFERS: usize = 16;
/// Un pezzo fermo per più di così = relay bloccato o troppo lento: si cambia relay.
const PIECE_STALL: Duration = Duration::from_secs(45);
/// Quanto un'offerta può restare in coda presso un fornitore con i posti pieni.
const QUEUE_WAIT: Duration = Duration::from_secs(10 * 60);
/// Ogni quanto chi ha solo una parte dei pezzi dice quali ne ha di nuovi.
const HAVE_EVERY: Duration = Duration::from_secs(20);
/// Richieste che chi scarica tiene da parte finché non ha qualcosa da offrire.
const MAX_WAITING: usize = 32;
/// Quanto si resta collegati a una fonte parziale che non ha più niente che ci serva: intanto può
/// ricevere altri pezzi.
const PARTIAL_IDLE: Duration = Duration::from_secs(70);
/// Ogni quanto si prova a chiedere a una fonte parziale un pezzo che non ha detto di avere, se da lei
/// non c'è altro da prendere.
const UNLISTED_EVERY: Duration = Duration::from_secs(10);
/// Pezzi promessi e non dati dopo i quali si lascia una fonte parziale.
const PARTIAL_MISSES: usize = 3;
/// Ogni quanto si cercano altre persone che scaricano la stessa cosa.
const PARTIAL_ASK_EVERY: Duration = Duration::from_secs(10 * 60);
/// Dopo quanto, se compare qualcuno di nuovo.
const PARTIAL_ASK_AGAIN: Duration = Duration::from_secs(60);
/// Quante persone nuove possono farci chiedere di nuovo, in un download.
const MAX_OTHERS: usize = 256;
/// Con meno pezzi mancanti di così non si cerca nessuno: si finisce prima.
const PARTIAL_MIN_MISSING: usize = 8;
/// Quanto il richiedente aspetta che il fornitore annunci il relay successivo.
const SWITCH_WAIT: Duration = Duration::from_secs(70);
const CHUNK: u64 = 1024;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn random16() -> [u8; 16] {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("generatore casuale del sistema");
    b
}

fn random24() -> [u8; 24] {
    let mut b = [0u8; 24];
    getrandom::fill(&mut b).expect("generatore casuale del sistema");
    b
}

fn parse_relay(relays: &[String], idx: usize) -> Result<RelayUrl> {
    relays[idx]
        .parse()
        .with_context(|| crate::tr!("cli.session.url_relay_non_valido", relays[idx]))
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// ---------------------------------------------------------------------------
// Fornitore (B)
// ---------------------------------------------------------------------------

pub struct Provider {
    /// File o cartella: per una cartella si servono anche i suoi file, per un file solo lui.
    pub kind: ContentKind,
    pub control: Control,
    pub store: Store,
    pub relays: Arc<RelayBook>,
    pub hash: Hash,
    pub size: u64,
    /// Posti in upload del nodo, condivisi da tutti i contenuti serviti.
    pub slots: Arc<UploadSlots>,
    /// Falso: si risponde solo alle richieste dalla casella postale, senza osservare la
    /// tabella in rete (i blocchi dei registri copiati, che ha quasi ogni nodo).
    pub table: bool,
    /// Vero: risponde anche alle richieste dalla casella postale. Solo per ciò che il nodo
    /// annuncia pubblicamente (registro e suoi blocchi): la casella non deve rivelare il resto.
    pub inbox: Option<Scope>,
    /// Il download di cui si offrono i pezzi già arrivati; `None` = si ha tutto il contenuto.
    pub partial: Option<Arc<Progress>>,
}

impl Provider {
    /// Ascolta le richieste per il file e serve ciascuna in parallelo. Non termina da sola.
    pub async fn serve(self: Arc<Self>) -> Result<()> {
        let file_hash: Bytes32 = *self.hash.as_bytes();
        let keys = table_keys(&file_hash);
        // Serviamo solo il contenuto annunciato (e il riempimento), non tutto lo store.
        crate::data::ensure_padding(&self.store).await.ok();
        let allowed =
            Arc::new(crate::data::allowed_hashes(&self.store, self.hash, self.kind).await);
        let mut requests = if self.table {
            self.control.watch_requests(&file_hash, self.inbox).await?
        } else {
            self.control
                .listen_local(&file_hash, self.inbox.unwrap_or(crate::control::MAIN_INBOX))
        };
        let waiting = Arc::new(tokio::sync::Semaphore::new(MAX_WAITING));
        // Chi smette di offrire dimentica anche le richieste in attesa.
        let _close = CloseOnDrop(waiting.clone());
        while let Some(sealed) = requests.recv().await {
            let Some(req) = open(&keys.seal_key, &sealed).and_then(|pt| decode::<Request>(&pt))
            else {
                continue; // non decifrabile: rumore o spam
            };
            let for_us = match &self.partial {
                None => req.version == VERSION,
                // Anche le nostre richieste arrivano qui: non ci si risponde da soli.
                Some(p) => {
                    [VERSION, PARTIAL_VERSION].contains(&req.version) && !p.is_ours(&req.session)
                }
            };
            if !for_us
                || now().saturating_sub(req.created) > REQUEST_MAX_AGE.as_secs()
                || req.created > now() + crate::relays::MAX_CLOCK_SKEW_SECS
            {
                continue;
            }
            let session = req.session;
            if self.partial.is_none() {
                self.slots.demand.asked(self.hash, session, now());
            }
            let me = self.clone();
            let allowed = allowed.clone();
            let waiting = waiting.clone();
            tokio::spawn(async move {
                if !me.something_to_offer(&req, waiting).await {
                    return;
                }
                let tag = hex(&req.session[..4]);
                match me.handle(req, allowed).await {
                    Ok(Some(t)) => {
                        me.slots.demand.served(me.hash, session);
                        println!("{}", crate::tr!("cli.session.fornitura_conclusa", tag, t))
                    }
                    Ok(None) => println!(
                        "{}",
                        crate::tr!("cli.session.il_richiedente_ha_gia_abbastanza", tag)
                    ),
                    Err(e) => println!(
                        "{}",
                        crate::tr!("cli.session.sessione_fallita", tag, format!("{e:#}"))
                    ),
                }
            });
        }
        Ok(())
    }

    /// Chi scarica può non avere ancora niente, o avere tutti i posti occupati: chi ha chiesto
    /// resta in attesa ancora un po', e un'offerta gli serve anche tra un minuto.
    async fn something_to_offer(
        &self,
        req: &Request,
        waiting: Arc<tokio::sync::Semaphore>,
    ) -> bool {
        let Some(p) = &self.partial else {
            return true;
        };
        p.note_other(req.session);
        let ready = || p.map().is_some() && !self.slots.full();
        if ready() {
            return true;
        }
        let Ok(_place) = waiting.clone().try_acquire_owned() else {
            return false;
        };
        while now().saturating_sub(req.created) <= REQUEST_MAX_AGE.as_secs() {
            tokio::time::sleep(Duration::from_secs(2)).await;
            if waiting.is_closed() {
                return false;
            }
            if ready() {
                return true;
            }
        }
        false
    }

    async fn handle(&self, req: Request, allowed: Arc<HashSet<Hash>>) -> Result<Option<String>> {
        let Some(talk) = self.slots.try_talk() else {
            return Ok(None);
        };
        let session = req.session;
        let _serving = match &self.partial {
            Some(p) => match Serving::start(p, session) {
                Some(s) => Some(s),
                None => return Ok(None),
            },
            None => None,
        };
        let offer: OfferId = random16();
        let ctx = pair_context(&session, &offer);
        let tag = hex(&session[..4]);
        println!(
            "{}",
            crate::tr!(
                "cli.session.richiesta_vista_s_dopo_la",
                tag,
                now().saturating_sub(req.created)
            )
        );
        let t = Instant::now();
        let reveal_b = random32();
        let secret = new_secret();
        let endpoint_b = *secret.public().as_bytes();

        // 1. Offerta con il nostro impegno e i relay che conosciamo; A risponde con il suo
        //    impegno e la lista comune.
        let my_relays = self.relays.current();
        // Posti in upload pieni: l'offerta va in coda, e chi ha un gettone passa davanti.
        // Il posto si prende solo a connessione avvenuta: una richiesta non costa nulla.
        let mut permit = None;
        let queued = self.slots.full();
        let commit_b = commit(&reveal_b, Role::Provider, &ctx);
        let (msg, allowed) = match &self.partial {
            None => {
                let msg = Call::Offer {
                    session,
                    offer,
                    commit_b,
                    size: self.size,
                    relays: my_relays.clone(),
                    queued,
                };
                (encode(&msg), allowed)
            }
            Some(p) => {
                // Chi ha solo una parte non mette nessuno in coda.
                let Some(map) = p.map().filter(|_| !queued) else {
                    return Ok(None);
                };
                let msg = Call::OfferPartial {
                    session,
                    offer,
                    commit_b,
                    relays: my_relays.clone(),
                    total: map.total() as u32,
                    map: map.wire(),
                };
                // L'indice di una cartella può essere arrivato dopo l'inizio dell'ascolto.
                let allowed = crate::data::allowed_hashes(&self.store, self.hash, self.kind).await;
                (encode(&msg), Arc::new(allowed))
            }
        };
        // La route del richiedente può non essersi ancora propagata: un secondo tentativo.
        let raw = match self.control.call(&req.route, msg.clone()).await {
            Ok(r) => r,
            Err(e) => {
                println!(
                    "{}",
                    crate::tr!(
                        "cli.session.offerta_senza_risposta_riprovo_tra",
                        tag,
                        format!("{e:#}")
                    )
                );
                tokio::time::sleep(Duration::from_secs(5)).await;
                self.control.call(&req.route, msg).await?
            }
        };
        let reply: Reply = decode(&raw)
            .ok_or_else(|| anyhow!(crate::tr!("cli.session.risposta_all_offerta_illeggibile")))?;
        let (commit_a, endpoint_a, common, token) = match reply {
            Reply::Accept {
                commit_a,
                endpoint_a,
                relays,
                token,
            } => (commit_a, endpoint_a, relays, token),
            Reply::Busy => return Ok(None),
            Reply::Error(e) => bail!("{}", crate::tr!("cli.session.offerta_rifiutata", e)),
            other => bail!(
                "{}",
                crate::tr!("cli.session.risposta_inattesa", format!("{other:?}"))
            ),
        };

        if !acceptable(&my_relays, &common) {
            bail!(
                "{}",
                crate::tr!(
                    "cli.session.lista_comune_dei_relay_non",
                    common.len(),
                    my_relays.len()
                )
            );
        }
        if queued {
            drop(talk);
            let priority = match token.as_deref().and_then(decode_token) {
                None => false,
                Some(t) => match self.relays.verifier.spend(&self.control, &t).await {
                    Ok(()) => true,
                    Err(e) => {
                        println!(
                            "{}",
                            crate::tr!("cli.session.gettone_rifiutato", tag, format!("{e:#}"))
                        );
                        false
                    }
                },
            };
            if !priority && self.slots.queue_full() {
                return Ok(None);
            }
            let (busy, total, _, _) = self.slots.status();
            println!(
                "{}",
                crate::tr!(
                    "cli.session.posti_in_upload_pieni_in",
                    tag,
                    busy,
                    total,
                    if priority {
                        crate::tr!("cli.session.with_priority")
                    } else {
                        String::new()
                    }
                )
            );
            permit = Some(
                tokio::time::timeout(QUEUE_WAIT, self.slots.acquire(priority))
                    .await
                    .with_context(|| crate::tr!("cli.session.coda_troppo_lunga"))?,
            );
        }

        // 2. Entrambi impegnati: riveliamo, A rivela a sua volta.
        let msg = Call::Reveal {
            session,
            offer,
            reveal_b,
            endpoint_b,
        };
        let reply: Reply =
            decode(&self.control.call(&req.route, encode(&msg)).await?).ok_or_else(|| {
                anyhow!(crate::tr!(
                    "cli.session.risposta_alla_rivelazione_illeggibile"
                ))
            })?;
        let reveal_a = match reply {
            Reply::Revealed { reveal_a } => reveal_a,
            Reply::Busy => return Ok(None),
            Reply::Error(e) => bail!("{}", crate::tr!("cli.session.rivelazione_rifiutata", e)),
            other => bail!(
                "{}",
                crate::tr!("cli.session.risposta_inattesa", format!("{other:?}"))
            ),
        };
        if commit(&reveal_a, Role::Requester, &ctx) != commit_a {
            bail!(
                "{}",
                crate::tr!("cli.session.il_richiedente_ha_rivelato_un")
            );
        }

        // Finché dura il trasferimento, A sa quali pezzi arrivano anche a noi.
        let _have = self.partial.clone().map(|p| {
            let (control, route) = (self.control.clone(), req.route.clone());
            AbortOnDrop(tokio::spawn(async move {
                let mut last = p.map();
                let mut lost = 0;
                while lost < 3 {
                    tokio::time::sleep(HAVE_EVERY).await;
                    let now = p.map();
                    if now == last {
                        continue;
                    }
                    let Some(map) = now.as_ref().map(PieceMap::wire) else {
                        continue;
                    };
                    let msg = encode(&Call::Have {
                        session,
                        offer,
                        map,
                    });
                    match control.call(&route, msg).await {
                        Ok(_) => (last, lost) = (now, 0),
                        Err(_) => lost += 1,
                    }
                }
            }))
        });

        // 3. Ordine dei relay estratto: il primo, e due riserve se quello non funziona.
        //    Serviamo solo l'endpoint di A.
        let order = rank_relays(&common, &reveal_a, &reveal_b, &ctx);
        let expected = EndpointId::from_bytes(&endpoint_a)
            .with_context(|| crate::tr!("cli.session.endpoint_del_richiedente_non_valido"))?;
        let negotiated = t.elapsed();
        for (attempt, &idx) in order.iter().take(MAX_RELAY_ATTEMPTS).enumerate() {
            let relay = parse_relay(&common, idx)?;
            if attempt == 0 {
                println!(
                    "{}",
                    crate::tr!(
                        "cli.session.relay_estratto_trattativa_s",
                        tag,
                        relay,
                        format!("{:.1}", negotiated.as_secs_f64())
                    )
                );
            } else {
                let msg = encode(&Call::Switch {
                    session,
                    offer,
                    attempt: attempt as u8,
                });
                match self
                    .control
                    .call(&req.route, msg)
                    .await
                    .ok()
                    .and_then(|r| decode::<Reply>(&r))
                {
                    Some(Reply::Switched) => {
                        println!(
                            "{}",
                            crate::tr!(
                                "cli.session.passo_al_relay_di_riserva",
                                tag,
                                attempt,
                                relay
                            )
                        )
                    }
                    _ => bail!(
                        "{}",
                        crate::tr!("cli.session.il_richiedente_non_ha_confermato")
                    ),
                }
            }
            let relay_node = self.relays.node_of(relay.as_str());
            if crate::data::relay_full(&relay, relay_node).await {
                println!("{}", crate::tr!("cli.session.relay_saturo", tag, relay));
                continue;
            }
            let ep = match relay_only_endpoint(
                secret.clone(),
                relay.clone(),
                relay_node,
                vec![iroh_blobs::ALPN.to_vec()],
            )
            .await
            {
                Ok(ep) => ep,
                Err(e) => {
                    println!(
                        "{}",
                        crate::tr!(
                            "cli.session.relay_non_disponibile",
                            tag,
                            relay,
                            format!("{e:#}")
                        )
                    );
                    self.relays.report_failure(relay.as_str());
                    continue;
                }
            };
            let (gate, connected, done) = GatedBlobs::new(&self.store, expected, allowed.clone());
            let router = Router::builder(ep).accept(iroh_blobs::ALPN, gate).spawn();
            let t = Instant::now();
            let outcome = match tokio::time::timeout(CONNECT_WAIT, connected).await {
                Ok(Ok(())) => {
                    permit = permit.take().or_else(|| self.slots.try_acquire());
                    if permit.is_none() {
                        // I posti si sono riempiti durante la trattativa.
                        router.shutdown().await.ok();
                        return Ok(None);
                    }
                    match tokio::time::timeout(TRANSFER_TIMEOUT, done).await {
                        Ok(Ok(o)) => o,
                        Ok(Err(_)) => ServeOutcome::Done,
                        Err(_) => {
                            router.shutdown().await.ok();
                            bail!(
                                "{}",
                                crate::tr!("cli.session.trasferimento_oltre_il_tempo_massimo")
                            );
                        }
                    }
                }
                // Il relay funziona ma il richiedente non c'è: fine. Provarne altri vorrebbe dire
                // farsi portare di relay in relay da chi non si presenta mai.
                _ => {
                    router.shutdown().await.ok();
                    bail!(
                        "{}",
                        crate::tr!("cli.session.il_richiedente_non_e_arrivato", tag, relay)
                    );
                }
            };
            router.shutdown().await.ok();
            if outcome == ServeOutcome::Done {
                return Ok(Some(format!(
                    "{:.1} s via {relay}",
                    t.elapsed().as_secs_f64()
                )));
            }
            if t.elapsed() < MIN_BEFORE_SWITCH
                && !crate::data::relay_unusable(&relay, relay_node).await
            {
                break;
            }
        }
        bail!(
            "{}",
            crate::tr!("cli.session.nessuno_dei_relay_estratti_ha")
        )
    }
}

/// Una richiesta a cui chi scarica sta rispondendo.
struct Serving(Arc<Progress>, SessionId);

impl Serving {
    fn start(p: &Arc<Progress>, s: SessionId) -> Option<Self> {
        let new = p.serving.lock().unwrap().insert(s);
        new.then(|| Self(p.clone(), s))
    }
}

impl Drop for Serving {
    fn drop(&mut self) {
        self.0.serving.lock().unwrap().remove(&self.1);
    }
}

struct CloseOnDrop(Arc<tokio::sync::Semaphore>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Ferma un'attività quando chi l'ha avviata finisce, comunque finisca.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

// ---------------------------------------------------------------------------
// Coda dei pezzi
// ---------------------------------------------------------------------------

/// Errori riconosciuti dal codice per tipo, non dal testo (che è tradotto).
macro_rules! typed_error {
    ($name:ident, $key:literal) => {
        #[derive(Debug, Clone, Copy)]
        pub struct $name;
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&crate::tr!($key))
            }
        }
        impl std::error::Error for $name {}
    };
}
typed_error!(NoProvider, "cli.err.no_provider");
typed_error!(RelayDown, "cli.err.relay_down");

/// L'errore (o uno dei suoi contesti) è di tipo `T`.
pub fn is_error<T: std::fmt::Display + std::fmt::Debug + Send + Sync + 'static>(
    e: &anyhow::Error,
) -> bool {
    e.downcast_ref::<T>().is_some()
}

/// Byte di un blocco di trasferimento (uguale ai pezzi e al riempimento).
const BLOCK: usize = crate::data::BLOCK_LEN;
/// Passo del riempimento per i registri del catalogo.
const SMALL_PAD: u64 = 64 << 10;

/// Gradino della scala: fino a 16 blocchi esatti, poi si tengono i 4 bit più significativi
/// (17→18, 33→36, 65→72 blocchi…). Il costo resta entro il 12,5%.
pub fn scale_blocks(n: u64) -> u64 {
    if n <= 16 {
        return n;
    }
    let e = 63 - n.leading_zeros() as u64;
    let step = 1u64 << (e - 3);
    n.div_ceil(step) * step
}

/// Volume finale di una connessione che ha trasferito `bytes` byte veri.
pub fn padded_total(bytes: u64, unit: u64, scale: bool) -> u64 {
    if bytes == 0 {
        return 0;
    }
    let blocks = bytes.div_ceil(unit);
    let blocks = if scale { scale_blocks(blocks) } else { blocks };
    blocks * unit
}

/// Coda per un file: solo i pezzi che lo store locale non ha già completi (o solo gli
/// intervalli chiesti).
async fn init_pieces(
    store: &Store,
    hash: Hash,
    size: u64,
    ranges: Option<&[(u64, u64)]>,
) -> Result<Pieces> {
    Ok(match ranges {
        None => Pieces::from_layout(store, &[(hash, size)]).await,
        Some(r) => {
            let mut p = Pieces::empty();
            p.add_ranges(hash, size, r);
            p
        }
    })
}

/// Scarica per intero un blob piccolo (indice di una collezione), se non c'è già.
async fn fetch_whole(store: &Store, conn: &Connection, hash: Hash) -> Result<()> {
    let have = store
        .remote()
        .local(hash)
        .await
        .map(|l| l.is_complete())
        .unwrap_or(false);
    if !have {
        store
            .remote()
            .execute_get(conn.clone(), GetRequest::blob(hash))
            .complete()
            .await?;
    }
    Ok(())
}

/// Indice di una cartella al massimo: 16 MiB, cioè circa 500.000 file.
pub const MAX_FOLDER_INDEX: u64 = 16 * 1024 * 1024;

/// Coda per una cartella: dal primo fornitore collegato prende l'indice della collezione
/// (elenco degli hash e nomi), poi la dimensione verificata di ogni file che manca.
async fn prepare_collection(store: &Store, conn: &Connection, root: Hash) -> Result<Pieces> {
    // L'indice va in memoria: se è enorme non è una cartella (o è fatta per riempirla).
    let (index, _) = iroh_blobs::get::request::get_verified_size(conn, &root)
        .await
        .map_err(|e| anyhow!("{e}"))
        .with_context(|| crate::tr!("cli.session.indice_della_cartella"))?;
    if index > MAX_FOLDER_INDEX || index % 32 != 0 {
        bail!(crate::tr!("cli.session.indice_non_valido", index));
    }
    fetch_whole(store, conn, root)
        .await
        .with_context(|| crate::tr!("cli.session.indice_della_cartella"))?;
    let links = HashSeq::try_from(store.get_bytes(root).await?)
        .map_err(|e| anyhow!(crate::tr!("cli.session.indice_non_valido", e)))?;
    let meta = links
        .iter()
        .next()
        .ok_or_else(|| anyhow!(crate::tr!("cli.session.indice_della_cartella_vuoto")))?;
    fetch_whole(store, conn, meta)
        .await
        .with_context(|| crate::tr!("cli.session.nomi_dei_file_della_cartella"))?;
    let collection = Collection::load(root, store)
        .await
        .map_err(|e| anyhow!(crate::tr!("cli.content.cartella_non_valida", e)))?;
    let mut sizes = JoinSet::new();
    // Nell'ordine dell'indice e senza doppioni: la divisione in pezzi è la stessa per tutti.
    let mut order: Vec<Hash> = Vec::new();
    let mut seen = HashSet::new();
    for (_, hash) in collection.iter() {
        let hash = *hash;
        if !seen.insert(hash) {
            continue;
        }
        order.push(hash);
        let (store, conn) = (store.clone(), conn.clone());
        sizes.spawn(async move {
            if let Ok(iroh_blobs::api::blobs::BlobStatus::Complete { size }) =
                store.blobs().status(hash).await
            {
                return (hash, Ok(size));
            }
            let size = iroh_blobs::get::request::get_verified_size(&conn, &hash)
                .await
                .map(|(s, _)| s);
            (hash, size.map_err(|e| anyhow!("{e}")))
        });
    }
    let mut found: HashMap<Hash, u64> = HashMap::new();
    while let Some(r) = sizes.join_next().await {
        let (hash, size) = r?;
        found.insert(
            hash,
            size.with_context(|| crate::tr!("cli.session.dimensione_di", hash.fmt_short()))?,
        );
    }
    let layout: Vec<(Hash, u64)> = order.iter().map(|h| (*h, found[h])).collect();
    Ok(Pieces::from_layout(store, &layout).await)
}

// ---------------------------------------------------------------------------
// Richiedente (A)
// ---------------------------------------------------------------------------

/// Avanzamento di un download, leggibile da un'altra parte del programma (interfaccia).
#[derive(Default)]
pub struct Progress {
    pub pieces_done: AtomicUsize,
    pub pieces_total: AtomicUsize,
    /// Byte ricevuti in questa sessione.
    pub bytes: AtomicU64,
    /// Byte già presenti alla partenza, e in tutto.
    pub bytes_have: AtomicU64,
    pub bytes_total: AtomicU64,
    /// Fonti collegate, e quante di queste hanno solo una parte dei pezzi.
    pub active_sources: AtomicUsize,
    pub partial_sources: AtomicUsize,
    /// I pezzi, per offrirli a chi scarica la stessa cosa. Restano anche a download fermo.
    pieces: Mutex<Option<Arc<Mutex<Pieces>>>>,
    /// Le nostre richieste di questo download.
    ours: Mutex<HashSet<SessionId>>,
    /// Richieste a cui stiamo già rispondendo: chi scarica le ripete, e basta un collegamento.
    serving: Mutex<HashSet<SessionId>>,
    /// Altri che scaricano la stessa cosa: richieste già viste, e se ce n'è una nuova.
    others: Mutex<HashSet<SessionId>>,
    new_other: std::sync::atomic::AtomicBool,
}

impl Progress {
    /// Quali pezzi abbiamo adesso (`None`: niente da offrire).
    pub fn map(&self) -> Option<PieceMap> {
        let pieces = self.pieces.lock().unwrap().clone()?;
        let map = pieces.lock().unwrap().map();
        map
    }

    /// Qualcun altro scarica la stessa cosa: se non lo sapevamo, conviene chiedere anche a lui.
    fn note_other(&self, s: SessionId) {
        let mut seen = self.others.lock().unwrap();
        if seen.len() < MAX_OTHERS && seen.insert(s) {
            self.new_other.store(true, Ordering::Relaxed);
        }
    }

    fn is_ours(&self, s: &SessionId) -> bool {
        self.ours.lock().unwrap().contains(s)
    }

    /// La coda dei pezzi è pronta: si conosce la dimensione vera.
    fn start(&self, p: &Pieces) {
        self.pieces_total.store(p.total(), Ordering::Relaxed);
        self.pieces_done.store(p.done, Ordering::Relaxed);
        self.bytes.store(0, Ordering::Relaxed);
        self.bytes_have.store(p.bytes_have, Ordering::Relaxed);
        self.bytes_total.store(p.bytes_total, Ordering::Relaxed);
    }
}

/// Controllo sulla dimensione vera prima di scaricare: riceve i byte che mancano.
pub type Admit = Arc<dyn Fn(u64) -> Result<()> + Send + Sync>;

pub struct FetchOptions {
    /// Fornitori in parallelo al massimo.
    pub max_sources: usize,
    /// Gettoni da spendere presso i fornitori con la coda piena.
    pub wallet: Option<Arc<Wallet>>,
    /// Relay verificati necessari nella directory per spendere un gettone: con meno, il
    /// gettone basterebbe a riconoscere chi lo spende (vedi [`MIN_RELAYS_TO_SPEND`]).
    pub min_relays_to_spend: usize,
    /// Nasconde anche il numero di blocchi: volume per connessione arrotondato a una scala
    /// a gradini (fino a +12,5% di traffico). I blocchi interi ci sono sempre.
    pub hide_sizes: bool,
    /// Riempie a passi di 64 KiB invece che di 4 MiB: per i registri del catalogo, che sono di
    /// pochi KB e che ogni nodo copia di continuo da tutti gli altri. Il relay capisce che è un
    /// registro e non un file, non quale.
    pub small_pad: bool,
    /// Quante volte ripubblicare la richiesta se restano pezzi e nessun fornitore attivo.
    pub max_rounds: usize,
    /// Dimensione massima accettata da un fornitore (`None`: [`MAX_OFFER_SIZE`]). La dimensione
    /// la dichiara il fornitore: senza tetto una cifra enorme bloccherebbe il download.
    pub max_size: Option<u64>,
    /// Dimensione attesa, se viene da una fonte sicura (una lista firmata) o serve a scegliere
    /// i pezzi (campionamento). Quella del catalogo non basta: la dichiara chiunque. La coda
    /// dei pezzi usa comunque la dimensione verificata sul contenuto.
    pub expected_size: Option<u64>,
    /// Controllo sulla dimensione vera, appena si conosce (spazio libero): se fallisce il
    /// download si ferma con quell'errore.
    pub admit: Option<Admit>,
    /// Solo questi intervalli di byte `[inizio, fine)` di un file (campionamento): niente
    /// download intero. `None`: tutto.
    pub ranges: Option<Vec<(u64, u64)>>,
    /// Percorsi delle caselle postali delle fonti note dal catalogo: il primo giro manda la
    /// richiesta direttamente a loro; se nessuno risponde si passa alla tabella del gruppo.
    pub direct: Vec<Vec<u8>>,
    /// Niente tabella del gruppo: se nessuna delle fonti dirette accetta si rinuncia subito.
    pub direct_only: bool,
    /// Prende pezzi anche da chi sta scaricando la stessa cosa.
    pub partial: bool,
    /// Dove ricordare le dimensioni vere dei file (vedi [`Pieces::save_layout`]).
    pub layout: Option<PathBuf>,
}

/// Attesa di una risposta dalle fonti contattate direttamente, prima di usare la tabella.
pub const DIRECT_WAIT: Duration = Duration::from_secs(15);

/// Dimensione massima di un file offerto, se chi scarica non ne indica una: 1 TiB
/// (al massimo 262.144 pezzi da 4 MiB in coda).
pub const MAX_OFFER_SIZE: u64 = 1 << 40;

/// Memoria locale dei relay: un trasferimento riuscito cancella i fallimenti.
/// Conta solo i guasti del relay stesso (non raggiungibile, pieno): un'interruzione a metà
/// può essere colpa dell'altro nodo, e un fornitore malevolo potrebbe interrompere apposta
/// sui relay onesti per farli mettere da parte e spingerci verso i suoi.
fn note_relay(book: &RelayBook, r: &SourceReport) {
    match (&r.error, r.bytes) {
        (Some(_), 0) if r.relay_down => book.report_failure(r.relay.as_str()),
        (None, b) if b > 0 => book.report_success(r.relay.as_str()),
        _ => {}
    }
}

pub struct SourceReport {
    pub relay: RelayUrl,
    pub bytes: u64,
    pub error: Option<String>,
    /// L'ultimo errore è del relay stesso (non raggiungibile).
    pub relay_down: bool,
    /// Aveva solo una parte dei pezzi.
    pub partial: bool,
}

pub struct FetchReport {
    /// Tempo fino alla prima trattativa conclusa.
    pub first_negotiation: Option<Duration>,
    pub transfer: Duration,
    pub bytes: u64,
    pub resumed_pieces: usize,
    pub total_pieces: usize,
    pub sources: Vec<SourceReport>,
}

/// Trattativa in corso con un fornitore, tra l'offerta e la rivelazione.
struct Pending {
    since: Instant,
    commit_b: Bytes32,
    reveal_a: Bytes32,
    secret: SecretKey,
    relays: Vec<String>,
    /// Offerta di un fornitore con i posti pieni: può arrivare la rivelazione anche dopo minuti.
    queued: bool,
    /// Offerta parziale: i pezzi che dice di avere.
    have: Option<SharedMap>,
}

pub async fn fetch(
    control: &Control,
    store: &Store,
    relays: &RelayBook,
    hash: Hash,
    kind: ContentKind,
    opts: &FetchOptions,
    progress: Option<Arc<Progress>>,
) -> Result<FetchReport> {
    let progress = progress.unwrap_or_default();
    if opts.direct_only && opts.direct.is_empty() {
        return Err(anyhow::Error::new(NoProvider));
    }
    let t0 = Instant::now();
    let file_hash: Bytes32 = *hash.as_bytes();
    let keys = table_keys(&file_hash);

    // La coda dei pezzi si prepara al primo collegamento riuscito: per un file serve la
    // dimensione verificata (quella dell'offerta la scrive chi offre), per una cartella l'indice.
    let refused: Arc<std::sync::OnceLock<String>> = Default::default();
    let queue: Arc<tokio::sync::OnceCell<Arc<Mutex<Pieces>>>> =
        Arc::new(tokio::sync::OnceCell::new());
    // Ripresa: le dimensioni vere sono già state controllate, non serve nessuno per cominciare.
    if let (None, Some(path)) = (&opts.ranges, &opts.layout) {
        // Le stesse di quando si è interrotto: un file, o i file dell'indice già arrivato.
        let layout = load_layout(path).ok();
        let fits = match (&layout, kind) {
            (Some(l), ContentKind::File) => l.len() == 1 && l[0].0 == hash,
            (Some(l), ContentKind::Folder) => {
                l.iter().all(|(h, _)| *h != hash)
                    && store
                        .remote()
                        .local(hash)
                        .await
                        .is_ok_and(|l| l.is_complete())
            }
            (None, _) => false,
        };
        if let Some(layout) = layout.filter(|_| fits) {
            let p = Pieces::from_layout(store, &layout).await;
            if let Some(admit) = &opts.admit {
                admit(p.bytes_total - p.bytes_have)?;
            }
            progress.start(&p);
            let p = Arc::new(Mutex::new(p));
            *progress.pieces.lock().unwrap() = Some(p.clone());
            let _ = queue.set(p);
        }
    }
    let mut first_negotiation = None;
    let mut transfer_start: Option<Instant> = None;
    let mut sources: Vec<SourceReport> = Vec::new();

    for round in 1..=opts.max_rounds {
        let session: SessionId = random16();
        progress.ours.lock().unwrap().insert(session);
        let mut listener = control.listen().await?;
        let req = Request {
            version: VERSION,
            session,
            route: listener.route.clone(),
            created: now(),
        };
        let t_pub = Instant::now();
        let sealed = seal(&keys.seal_key, &encode(&req), random24());
        // Primo giro: direttamente alle fonti note, se ce ne sono e almeno una accetta.
        let direct_accepted = if round == 1 && !opts.direct.is_empty() {
            // In ordine (per i registri prima l'autore), fermandosi appena accettano abbastanza
            // fonti: le altre caselle non vengono disturbate.
            let bucket = latens::proto::request_bucket(&file_hash);
            let mut ok = 0usize;
            for route in opts.direct.iter().cloned() {
                if ok >= opts.max_sources.max(1) {
                    break;
                }
                ok += crate::inbox::send(control, &route, bucket, sealed.clone()).await as usize;
            }
            println!(
                "{}",
                crate::tr!("cli.session.richiesta_diretta", opts.direct.len(), ok)
            );
            ok
        } else {
            0
        };
        let (slot, round_timeout) = if direct_accepted > 0 {
            (None, DIRECT_WAIT)
        } else if opts.direct_only {
            break;
        } else {
            let slot = control.publish_request(&file_hash, sealed).await?;
            println!(
                "{}",
                crate::tr!(
                    "cli.session.richiesta_pubblicata_giro_a_s",
                    round,
                    format!("{:.1}", t0.elapsed().as_secs_f64()),
                    format!("{:.1}", t_pub.elapsed().as_secs_f64()),
                    slot.map(|s| s.to_string()).unwrap_or_else(|| "-".into())
                )
            );
            (slot, offer_timeout(round))
        };

        let mut pending: HashMap<OfferId, Pending> = HashMap::new();
        // Per ogni fornitore attivo: dove segnalare il cambio di relay annunciato da B.
        let mut switchers: HashMap<OfferId, tokio::sync::watch::Sender<usize>> = HashMap::new();
        // Mappe delle fonti parziali accettate in questo giro.
        let mut maps: HashMap<OfferId, SharedMap> = HashMap::new();
        let mut workers: JoinSet<SourceReport> = JoinSet::new();
        let mut idle_since = Instant::now();
        // Richieste rivolte a chi sta scaricando la stessa cosa.
        let extra: Arc<Mutex<Option<u16>>> = Arc::default();
        let mut last_ask = Instant::now();
        let mut ask_partial = last_ask
            + if slot.is_some() {
                PARTIAL_ASK_EVERY
            } else {
                Duration::ZERO
            };

        loop {
            if queue.get().is_some_and(|p| p.lock().unwrap().complete()) {
                break;
            }
            // Offerte rimaste a metà (fornitore sparito prima di rivelare) scadono dopo 60 s.
            pending.retain(|_, p| {
                p.since.elapsed()
                    < if p.queued {
                        QUEUE_WAIT + Duration::from_secs(60)
                    } else {
                        REVEAL_WAIT
                    }
            });
            // Le offerte in coda non occupano il posto di chi può servire subito.
            let waiting = pending.values().filter(|p| p.queued).count();
            let active = workers.len() + pending.len() - waiting;
            let partial = progress.partial_sources.load(Ordering::Relaxed);
            let complete_sources = workers.len().saturating_sub(partial);
            if last_ask.elapsed() >= PARTIAL_ASK_AGAIN
                && progress.new_other.swap(false, Ordering::Relaxed)
            {
                ask_partial = last_ask;
            }
            if opts.partial
                && ask_partial <= Instant::now()
                && workers.len() < opts.max_sources
                && queue
                    .get()
                    .is_some_and(|q| q.lock().unwrap().missing() >= PARTIAL_MIN_MISSING)
            {
                last_ask = Instant::now();
                ask_partial = last_ask + PARTIAL_ASK_EVERY;
                let req = Request {
                    // Senza fonti complete si torna a cercare anche quelle.
                    version: if complete_sources > 0 {
                        PARTIAL_VERSION
                    } else {
                        VERSION
                    },
                    session,
                    route: listener.route.clone(),
                    created: now(),
                };
                let sealed = seal(&keys.seal_key, &encode(&req), random24());
                let (control, extra) = (control.clone(), extra.clone());
                tokio::spawn(async move {
                    let old = extra.lock().unwrap().take();
                    if let Some(old) = old {
                        control.clear_request(&file_hash, old).await.ok();
                    }
                    if let Ok(new) = control.publish_request(&file_hash, sealed).await {
                        *extra.lock().unwrap() = new;
                    }
                });
            }
            let wait = round_timeout.saturating_sub(idle_since.elapsed());
            if active == 0 && waiting == 0 && wait.is_zero() {
                break; // nessun fornitore da troppo: si ripubblica
            }
            tokio::select! {
                call = listener.calls.recv() => {
                    let Some(IncomingCall { msg, reply }) = call else { break };
                    let answer = match decode::<Call>(&msg) {
                        Some(Call::Offer { session: s, offer, commit_b, size, relays: theirs, queued }) if s == session => {
                            let mine = relays.current();
                            let common = intersect(&mine, &theirs);
                            if size > opts.max_size.unwrap_or(MAX_OFFER_SIZE)
                                || opts.expected_size.is_some_and(|e| e != size)
                            {
                                Reply::Error(crate::tr!("cli.session.offer_too_big", size))
                            } else if !acceptable(&theirs, &common) || common.len() * 2 < mine.len() {
                                Reply::Error(crate::tr!("cli.session.troppo_pochi_relay_in_comune", common.len(), mine.len(), theirs.len()))
                            } else if complete_sources >= opts.max_sources
                                || active >= opts.max_sources + SPARE_OFFERS
                                || (queued && (complete_sources > 0 || waiting >= MAX_QUEUED_OFFERS))
                            {
                                // Un fornitore in coda serve solo se non stiamo già scaricando.
                                Reply::Busy
                            } else {
                                let reveal_a = random32();
                                let secret = new_secret();
                                let endpoint_a = *secret.public().as_bytes();
                                let commit_a = commit(&reveal_a, Role::Requester, &pair_context(&session, &offer));
                                let enough_relays = relays.directory_len() >= opts.min_relays_to_spend;
                                // Solo a una fonte contattata direttamente: nella tabella della rete
                                // chiunque legge la richiesta, si dice in coda e incassa.
                                let token = if queued && enough_relays && direct_accepted > 0 { opts.wallet.as_ref().and_then(|w| w.take()).map(|t| encode_token(&t)) } else { None };
                                if queued {
                                    let why = if token.is_some() {
                                        crate::tr!("cli.session.spending_token")
                                    } else if !enough_relays {
                                        crate::tr!("cli.session.network_small_no_tokens")
                                    } else {
                                        crate::tr!("cli.session.no_token_wait")
                                    };
                                    println!("{}", crate::tr!("cli.session.fornitore_con_la_coda_piena", hex(&offer[..3]), why));
                                }
                                pending.insert(offer, Pending { since: Instant::now(), commit_b, reveal_a, secret, relays: common.clone(), queued, have: None });
                                Reply::Accept { commit_a, endpoint_a, relays: common, token }
                            }
                        }
                        Some(Call::OfferPartial { session: s, offer, commit_b, relays: theirs, total, map }) if s == session && opts.partial => {
                            let mine = relays.current();
                            let common = intersect(&mine, &theirs);
                            let map = PieceMap::from_wire(total as usize, map);
                            // Senza coda si può cominciare solo da un file, e solo da chi ha
                            // l'ultimo pezzo: è quello che prova la dimensione vera.
                            let useful = map.as_ref().is_some_and(|m| match queue.get() {
                                Some(q) => q.lock().unwrap().wants(m),
                                None => kind == ContentKind::File && m.has(m.total() - 1),
                            });
                            let waiting_partial = pending.values().filter(|p| p.have.is_some()).count();
                            // Finché c'è una fonte completa, metà dei posti al massimo.
                            let room = if complete_sources > 0 { (opts.max_sources / 2).max(1) } else { opts.max_sources };
                            match map {
                                Some(map) if useful
                                    && partial + waiting_partial < room
                                    && acceptable(&theirs, &common)
                                    && common.len() * 2 >= mine.len() =>
                                {
                                    let reveal_a = random32();
                                    let secret = new_secret();
                                    let endpoint_a = *secret.public().as_bytes();
                                    let commit_a = commit(&reveal_a, Role::Requester, &pair_context(&session, &offer));
                                    let have: SharedMap = Arc::new(Mutex::new(map));
                                    pending.insert(offer, Pending { since: Instant::now(), commit_b, reveal_a, secret, relays: common.clone(), queued: false, have: Some(have) });
                                    Reply::Accept { commit_a, endpoint_a, relays: common, token: None }
                                }
                                _ => Reply::Busy,
                            }
                        }
                        Some(Call::Have { session: s, offer, map }) if s == session => {
                            match maps.get(&offer) {
                                Some(m) => {
                                    let mut m = m.lock().unwrap();
                                    if let Some(new) = PieceMap::from_wire(m.total(), map) {
                                        *m = new;
                                    }
                                    Reply::Switched
                                }
                                None => Reply::Busy,
                            }
                        }
                        Some(Call::Reveal { session: s, offer, reveal_b, endpoint_b }) if s == session => {
                            match pending.remove(&offer) {
                                None => Reply::Error("offerta sconosciuta".into()),
                                Some(p) if p.have.is_none() && complete_sources >= opts.max_sources => Reply::Busy,
                                Some(p) => {
                                    let ctx = pair_context(&session, &offer);
                                    if commit(&reveal_b, Role::Provider, &ctx) != p.commit_b {
                                        Reply::Error("impegno non rispettato".into())
                                    } else {
                                        let order: Vec<RelayUrl> = rank_relays(&p.relays, &p.reveal_a, &reveal_b, &ctx)
                                            .into_iter()
                                            .take(MAX_RELAY_ATTEMPTS)
                                            .map(|i| parse_relay(&p.relays, i))
                                            .collect::<Result<_>>()?;
                                        first_negotiation.get_or_insert(t0.elapsed());
                                        transfer_start.get_or_insert_with(Instant::now);
                                        println!("{}", crate::tr!("cli.session.fornitore_su_s", hex(&offer[..3]), order[0], format!("{:.1}", t0.elapsed().as_secs_f64())));
                                        let nodes = order.iter().map(|r| (r.clone(), relays.node_of(r.as_str()))).collect();
                                        let pieces = Source { nodes, queue: queue.clone(), root: hash, kind, pad_scale: opts.hide_sizes, pad_unit: if opts.small_pad { SMALL_PAD } else { BLOCK as u64 }, max_size: opts.max_size.unwrap_or(MAX_OFFER_SIZE), expected_size: opts.expected_size, ranges: opts.ranges.clone(), admit: opts.admit.clone(), refused: refused.clone(), have: p.have.clone(), layout: opts.layout.clone() };
                                        progress.active_sources.fetch_add(1, Ordering::Relaxed);
                                        if let Some(m) = p.have {
                                            progress.partial_sources.fetch_add(1, Ordering::Relaxed);
                                            if let Some(q) = queue.get() {
                                                q.lock().unwrap().add_peer(&m);
                                            }
                                            maps.insert(offer, m);
                                        }
                                        let (tx, rx) = tokio::sync::watch::channel(0usize);
                                        switchers.insert(offer, tx);
                                        workers.spawn(source_worker(store.clone(), order, endpoint_b, p.secret, pieces, progress.clone(), rx));
                                        Reply::Revealed { reveal_a: p.reveal_a }
                                    }
                                }
                            }
                        }
                        Some(Call::Switch { session: s, offer, attempt }) if s == session => {
                            match switchers.get(&offer) {
                                Some(tx) if (attempt as usize) < MAX_RELAY_ATTEMPTS && attempt as usize > *tx.borrow() => {
                                    let _ = tx.send(attempt as usize);
                                    Reply::Switched
                                }
                                _ => Reply::Error("cambio di relay non valido".into()),
                            }
                        }
                        _ => Reply::Busy,
                    };
                    let _ = reply.send(encode(&answer));
                }
                Some(res) = workers.join_next(), if !workers.is_empty() => {
                    progress.active_sources.fetch_sub(1, Ordering::Relaxed);
                    if let Ok(r) = res {
                        if r.partial {
                            progress.partial_sources.fetch_sub(1, Ordering::Relaxed);
                        }
                        if let Some(e) = &r.error {
                            println!("{}", crate::tr!("cli.session.fornitore_su_perso", r.relay, e));
                        }
                        note_relay(relays, &r);
                        sources.push(r);
                    }
                    if let Some(why) = refused.get() {
                        if let Some(slot) = slot {
                            control.clear_request(&file_hash, slot).await.ok();
                        }
                        bail!("{why}");
                    }
                    idle_since = Instant::now();
                }
                _ = tokio::time::sleep(wait.clamp(Duration::from_millis(100), Duration::from_secs(5))) => {}
            }
        }

        // La richiesta di questo giro non serve più: la togliamo dalla tabella.
        if let Some(slot) = slot {
            control.clear_request(&file_hash, slot).await.ok();
        }
        let old = extra.lock().unwrap().take();
        if let Some(old) = old {
            control.clear_request(&file_hash, old).await.ok();
        }

        // File completo: le connessioni rimaste (es. a metà di un cambio di relay) non
        // servono più. Altrimenti, fine giro: chi lavora ancora finisce i suoi pezzi.
        // Prima si lascia qualche secondo a chi sta chiudendo (riempimento compreso).
        let complete = queue.get().is_some_and(|p| p.lock().unwrap().complete());
        let grace = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let next = if complete {
                match tokio::time::timeout_at(grace, workers.join_next()).await {
                    Ok(n) => n,
                    Err(_) => {
                        workers.abort_all();
                        workers.join_next().await
                    }
                }
            } else {
                workers.join_next().await
            };
            let Some(res) = next else { break };
            progress.active_sources.fetch_sub(1, Ordering::Relaxed);
            if let Ok(r) = res {
                if r.partial {
                    progress.partial_sources.fetch_sub(1, Ordering::Relaxed);
                }
                note_relay(relays, &r);
                sources.push(r);
            }
        }
        if queue.get().is_some_and(|p| p.lock().unwrap().complete()) {
            break;
        }
    }

    let pieces = queue
        .get()
        .cloned()
        .ok_or_else(|| anyhow::Error::new(NoProvider))?;
    let (done, total, resumed) = {
        let p = pieces.lock().unwrap();
        (p.done, p.total(), p.resumed)
    };
    if done < total {
        bail!(
            "{}",
            crate::tr!(
                "cli.session.scaricati_pezzi_rilancia_lo_stesso",
                done,
                total
            )
        );
    }
    let info = store.remote().local(hash).await?;
    if opts.ranges.is_none() && !info.is_complete() {
        bail!("{}", crate::tr!("cli.session.tutti_i_pezzi_ricevuti_ma"));
    }
    if kind == ContentKind::Folder {
        let c = Collection::load(hash, store)
            .await
            .map_err(|e| anyhow!(crate::tr!("cli.content.cartella_non_valida", e)))?;
        for (name, h) in c.iter() {
            if !store
                .remote()
                .local(*h)
                .await
                .map(|l| l.is_complete())
                .unwrap_or(false)
            {
                bail!("{}", crate::tr!("cli.session.file_incompleto", name));
            }
        }
    }
    Ok(FetchReport {
        first_negotiation,
        transfer: transfer_start.map(|t| t.elapsed()).unwrap_or_default(),
        bytes: sources.iter().map(|s| s.bytes).sum(),
        resumed_pieces: resumed,
        total_pieces: total,
        sources,
    })
}

/// Dove una connessione prende il lavoro: la coda condivisa (preparata dal primo che si
/// collega, se è una cartella).
#[derive(Clone)]
struct Source {
    /// Identità dei relay estratti, dalla rubrica (vedi [`crate::relay_tls`]).
    nodes: std::collections::HashMap<RelayUrl, Option<Bytes32>>,
    queue: Arc<tokio::sync::OnceCell<Arc<Mutex<Pieces>>>>,
    root: Hash,
    kind: ContentKind,
    /// Arrotonda il volume della connessione al gradino successivo (non solo al blocco).
    pad_scale: bool,
    pad_unit: u64,
    max_size: u64,
    expected_size: Option<u64>,
    ranges: Option<Vec<(u64, u64)>>,
    admit: Option<Admit>,
    /// Motivo per cui `admit` ha fermato il download.
    refused: Arc<std::sync::OnceLock<String>>,
    /// Fonte parziale: i pezzi che ha adesso.
    have: Option<SharedMap>,
    layout: Option<PathBuf>,
}

impl Source {
    fn node_of(&self, relay: &RelayUrl) -> Option<Bytes32> {
        self.nodes.get(relay).copied().flatten()
    }

    /// Prepara la coda dei pezzi con i dati veri, presi e verificati da questo fornitore.
    /// Ognuno lo fa per sé e vale il primo che riesce: chi si blocca o mente non ferma gli altri.
    async fn prepare(&self, store: &Store, conn: &Connection) -> Result<Pieces> {
        let p = if self.kind == ContentKind::Folder {
            prepare_collection(store, conn, self.root).await?
        } else {
            let (size, _) = tokio::time::timeout(
                PIECE_STALL,
                iroh_blobs::get::request::get_verified_size(conn, &self.root),
            )
            .await?
            .map_err(|e| anyhow!("{e}"))?;
            if size > self.max_size || self.expected_size.is_some_and(|e| e != size) {
                bail!("{}", crate::tr!("cli.session.offer_too_big", size));
            }
            init_pieces(store, self.root, size, self.ranges.as_deref()).await?
        };
        if let Some(admit) = &self.admit {
            if let Err(e) = admit(p.bytes_total - p.bytes_have) {
                let _ = self.refused.set(format!("{e:#}"));
                return Err(e);
            }
        }
        Ok(p)
    }
}

/// Pezzo in lavorazione: se il tentativo viene interrotto (cambio di relay, errore) torna
/// in coda da solo.
struct PieceGuard {
    pieces: Arc<Mutex<Pieces>>,
    piece: Option<usize>,
}

impl Drop for PieceGuard {
    fn drop(&mut self) {
        if let Some(p) = self.piece.take() {
            self.pieces.lock().unwrap().give_back(p);
        }
    }
}

/// Connessione verso un fornitore: prende pezzi dalla coda comune finché ce ne sono.
/// `relays` è l'ordine estratto (il primo più le riserve); il fornitore annuncia via
/// `switch` quando passa al successivo. Se un pezzo resta fermo, chiediamo noi il cambio.
#[allow(clippy::too_many_arguments)]
async fn source_worker(
    store: Store,
    relays: Vec<RelayUrl>,
    endpoint_b: Bytes32,
    secret: SecretKey,
    source: Source,
    progress: Arc<Progress>,
    mut switch: tokio::sync::watch::Receiver<usize>,
) -> SourceReport {
    let bytes = Arc::new(AtomicU64::new(0));
    let mut attempt = 0usize;
    let mut error = None;
    let mut relay_down = false;
    // Relay di riserva annunciato dal fornitore: si segue solo se quello in uso non va anche per
    // noi. Altrimenti un fornitore malevolo ci porterebbe di relay in relay fino al suo.
    let mut announced: Option<usize> = None;
    loop {
        let relay = relays[attempt].clone();
        let before = bytes.load(Ordering::Relaxed);
        let run = attempt_source(
            &store,
            &relay,
            &endpoint_b,
            secret.clone(),
            &source,
            &progress,
            &bytes,
        );
        tokio::pin!(run);
        let follow = loop {
            tokio::select! {
                r = &mut run => match r {
                    Ok(()) => {
                        error = None;
                        relay_down = false;
                        break None;
                    }
                    Err(e) => {
                        relay_down = is_error::<RelayDown>(&e);
                        error = Some(format!("{e:#}"));
                        // Relay guasto, o trasferimento cominciato e poi fermo.
                        break Some(relay_down || bytes.load(Ordering::Relaxed) > before);
                    }
                },
                Ok(()) = switch.changed() => {
                    announced = Some(*switch.borrow_and_update());
                    if crate::data::relay_unusable(&relay, source.node_of(&relay)).await {
                        break Some(true);
                    }
                }
            }
        };
        match follow {
            Some(true) => {}
            _ => break,
        }
        let next = match announced.take().filter(|n| *n > attempt) {
            Some(n) => n,
            None if attempt + 1 >= relays.len() => break,
            // File già completo grazie alle altre fonti: inutile aspettare un nuovo relay.
            None if source
                .queue
                .get()
                .is_some_and(|p| p.lock().unwrap().complete()) =>
            {
                break
            }
            // Il fornitore decide il relay successivo e ce lo annuncia; se tace, è sparito.
            None => match tokio::time::timeout(SWITCH_WAIT, switch.changed()).await {
                Ok(Ok(())) => *switch.borrow_and_update(),
                _ => break,
            },
        };
        if next <= attempt || next >= relays.len() {
            break;
        }
        println!(
            "{}",
            crate::tr!(
                "cli.session.fornitore_passa_al_relay_di",
                next,
                relays[next]
            )
        );
        attempt = next;
    }
    SourceReport {
        relay: relays[attempt].clone(),
        bytes: bytes.load(Ordering::Relaxed),
        error,
        relay_down,
        partial: source.have.is_some(),
    }
}

/// Un tentativo su un relay: collegamento al fornitore e pezzi finché ce ne sono.
#[allow(clippy::too_many_arguments)]
async fn attempt_source(
    store: &Store,
    relay: &RelayUrl,
    endpoint_b: &Bytes32,
    secret: SecretKey,
    source: &Source,
    progress: &Arc<Progress>,
    bytes: &AtomicU64,
) -> Result<()> {
    let node = source.node_of(relay);
    let ep = relay_only_endpoint(secret, relay.clone(), node, vec![]).await?;
    let peer = EndpointId::from_bytes(endpoint_b)
        .with_context(|| crate::tr!("cli.session.endpoint_del_fornitore_non_valido"))?;
    let addr = EndpointAddr::from_parts(
        peer,
        [TransportAddr::Relay(crate::data::dial(relay, node).0)],
    );
    let conn = tokio::time::timeout(PEER_WAIT, async {
        loop {
            match ep.connect(addr.clone(), iroh_blobs::ALPN).await {
                Ok(c) => break c,
                Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
            }
        }
    })
    .await
    .map_err(|_| {
        anyhow!(crate::tr!(
            "cli.session.fornitore_non_raggiungibile_su",
            relay
        ))
    })?;
    if conn.paths().iter().any(|p| p.is_ip()) {
        bail!(
            "{}",
            crate::tr!("cli.session.percorso_diretto_rilevato_violazione_del")
        );
    }
    let pieces = match source.queue.get() {
        Some(q) => q.clone(),
        None => {
            let p = source.prepare(store, &conn).await?;
            source
                .queue
                .get_or_init(|| async {
                    progress.start(&p);
                    if let Some(path) = &source.layout {
                        let _ = p.save_layout(path);
                    }
                    if source.kind == ContentKind::Folder {
                        println!(
                            "{}",
                            crate::tr!(
                                "cli.session.cartella_pezzi_gia_presenti_in",
                                p.total(),
                                p.resumed
                            )
                        );
                    } else if p.resumed > 0 {
                        println!(
                            "{}",
                            crate::tr!(
                                "cli.session.ripresa_pezzi_gia_presenti_in",
                                p.resumed,
                                p.total()
                            )
                        );
                    }
                    let p = Arc::new(Mutex::new(p));
                    if source.ranges.is_none() {
                        *progress.pieces.lock().unwrap() = Some(p.clone());
                    }
                    p
                })
                .await
                .clone()
        }
    };
    if let Some(m) = &source.have {
        let mut p = pieces.lock().unwrap();
        // Accettata prima di conoscere la dimensione vera: la sua mappa non è di questo file.
        if m.lock().unwrap().total() != p.total() {
            bail!("{}", crate::tr!("cli.session.offer_too_big", 0));
        }
        p.add_peer(m);
    }
    let mut misses = 0usize;
    let mut idle_since = Instant::now();
    let mut last_try = Instant::now();
    let mut conn_bytes = 0u64;
    loop {
        let mut unlisted = false;
        let next = {
            let mut p = pieces.lock().unwrap();
            let mut next = p
                .take(source.have.as_ref())
                .or_else(|| p.take_slow(source.have.as_ref()));
            if next.is_none() && source.have.is_some() && last_try.elapsed() >= UNLISTED_EVERY {
                last_try = Instant::now();
                next = p.take_unlisted();
                unlisted = next.is_some();
            }
            let next = next.map(|i| (i, p.request(i)));
            if next.is_none()
                && source.have.is_some()
                && !p.complete()
                && idle_since.elapsed() < PARTIAL_IDLE
            {
                None
            } else {
                Some(next)
            }
        };
        let Some(next) = next else {
            // Fonte parziale senza niente che ci serva: tra poco potrebbe averlo.
            tokio::time::sleep(Duration::from_secs(1)).await;
            if conn.close_reason().is_some() {
                break;
            }
            continue;
        };
        let Some((piece, request)) = next else { break };
        let mut guard = PieceGuard {
            pieces: pieces.clone(),
            piece: Some(piece),
        };
        let get = store.remote().execute_get(conn.clone(), request).complete();
        match tokio::time::timeout(PIECE_STALL, get).await {
            Ok(Ok(stats)) => {
                guard.piece = None;
                idle_since = Instant::now();
                // Limite di download del nodo: si paga il pezzo ricevuto prima di chiedere il
                // prossimo (pezzi da 4 MiB: la media regge, la raffica resta di un pezzo).
                crate::data::DOWNLOAD_LIMIT
                    .take(stats.payload_bytes_read)
                    .await;
                conn_bytes += stats.payload_bytes_read;
                bytes.fetch_add(stats.payload_bytes_read, Ordering::Relaxed);
                if let Some(m) = source.have.as_ref().filter(|_| unlisted) {
                    // La mappa era vecchia: probabilmente ha anche gli altri.
                    m.lock().unwrap().set(piece, true);
                    last_try -= UNLISTED_EVERY;
                }
                let done = {
                    let mut p = pieces.lock().unwrap();
                    if p.finish(piece) {
                        progress
                            .bytes
                            .fetch_add(p.bytes_of(piece), Ordering::Relaxed);
                    }
                    p.done
                };
                progress.pieces_done.store(done, Ordering::Relaxed);
            }
            // Non aveva detto di averlo: nessuna colpa.
            Ok(Err(_)) if unlisted && conn.close_reason().is_none() => {}
            // Una mappa può essere vecchia o falsa: quel pezzo non lo si chiede più a lei.
            Ok(Err(_))
                if source.have.is_some()
                    && misses + 1 < PARTIAL_MISSES
                    && conn.close_reason().is_none() =>
            {
                misses += 1;
                if let Some(m) = &source.have {
                    m.lock().unwrap().set(piece, false);
                }
            }
            Ok(Err(e)) => {
                conn.close(SWITCH_CODE.into(), b"cambio relay");
                bail!("{}", crate::tr!("cli.session.pezzo", piece, e));
            }
            Err(_) => {
                conn.close(SWITCH_CODE.into(), b"cambio relay");
                bail!(
                    "{}",
                    crate::tr!(
                        "cli.session.pezzo_fermo_da_s_su",
                        piece,
                        PIECE_STALL.as_secs(),
                        relay
                    )
                );
            }
        }
    }
    // Riempimento: il volume di questa connessione diventa un multiplo esatto del blocco
    // (o il gradino successivo della scala), così il relay non ne ricava la dimensione.
    let target = padded_total(conn_bytes, source.pad_unit, source.pad_scale);
    let mut missing = target - conn_bytes;
    let padding = crate::data::padding_hash();
    while missing > 0 {
        let n = missing.min(BLOCK as u64);
        let chunks = n.div_ceil(CHUNK);
        let req = GetRequest::blob_ranges(
            padding,
            ChunkRanges::from(bao_tree::ChunkNum(0)..bao_tree::ChunkNum(chunks)),
        );
        match store
            .remote()
            .execute_get(conn.clone(), req)
            .complete()
            .await
        {
            Ok(_) => missing -= n,
            Err(e) => {
                println!(
                    "{}",
                    crate::tr!("cli.session.riempimento_interrotto_il_fornitore_non", e)
                );
                break;
            }
        }
    }
    if conn_bytes > 0 {
        println!(
            "{}",
            crate::tr!(
                "cli.session.connessione_chiusa_mib_di_dati",
                format!("{:.1}", conn_bytes as f64 / 1048576.0),
                format!("{:.1}", (target - conn_bytes - missing) as f64 / 1048576.0)
            )
        );
    }
    conn.close(0u32.into(), b"fatto");
    ep.close().await;
    Ok(())
}

#[cfg(test)]
mod padding_tests {
    use super::*;

    #[test]
    fn scala_a_gradini() {
        for n in 1..=16 {
            assert_eq!(scale_blocks(n), n);
        }
        assert_eq!(scale_blocks(17), 18);
        assert_eq!(scale_blocks(33), 36);
        assert_eq!(scale_blocks(65), 72);
        for n in 1..5000u64 {
            let s = scale_blocks(n);
            assert!(s >= n && (s - n) * 8 <= n, "n={n} s={s}");
        }
    }

    #[test]
    fn volume_a_blocchi_interi() {
        let b = BLOCK as u64;
        assert_eq!(padded_total(0, b, false), 0);
        assert_eq!(padded_total(1, b, false), b);
        assert_eq!(padded_total(b, b, false), b);
        assert_eq!(padded_total(17 * b - 5, b, true), 18 * b);
        assert_eq!(padded_total(300, SMALL_PAD, false), 64 << 10);
        assert_eq!(padded_total(70_000, SMALL_PAD, false), 128 << 10);
    }
}
