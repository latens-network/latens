# Progetto: chi scarica fornisce anche

Stato: **approvato il 30/12/2026**, in due versioni (sezione 9). La 0.5.0 è scritta e provata nel ramo `prossima` (30/12/2026).

## 1. Cosa cambia

Oggi in Latens fornisce solo chi condivide una cartella. Chi scarica prende e basta: se la fonte si
spegne a metà, tutti restano fermi, anche se insieme avrebbero tutti i pezzi.

Dopo:

1. **mentre scarichi**, offri agli altri i pezzi che hai già;
2. **a download finito**, quel file resta in condivisione. Solo quel file, mai la cartella.

Attivo di default, con un interruttore in Impostazioni: *Condividi quello che scarico*.

## 2. Mentre si scarica

**Come ci si trova.** Chi scarica un file pubblica già una richiesta che può leggere solo chi ne
conosce l'hash. Basta che anche gli altri che lo stanno scaricando ascoltino quelle richieste e
rispondano. Niente entra nel catalogo e non serve nessuno pseudonimo.

**Cosa ci si dice.** Una nuova offerta, *parziale*, con la mappa dei pezzi disponibili: 1 bit ogni
4 MiB, cioè circa 1,3 KB per un file da 40 GB. Mentre il trasferimento è aperto chi fornisce manda la
mappa aggiornata ogni 20 secondi.

**Compatibilità.** È un messaggio nuovo: i nodi vecchi non lo riconoscono, rispondono "occupato"
e continuano a usare solo le fonti complete. Non serve aggiornare tutti insieme.

**Tre modifiche necessarie allo scaricamento:**

| Oggi | Perché non basta | Dopo |
|---|---|---|
| I pezzi si prendono in ordine, dal primo all'ultimo | Tutti avrebbero gli stessi pezzi e niente da scambiarsi | Prima i pezzi più rari tra le fonti collegate, a caso tra quelli pari |
| Ogni fonte ha tutto | Una fonte parziale no | A ognuna si chiedono solo i pezzi che ha |
| Un pezzo non ricevuto fa chiudere la fonte | Una mappa può essere vecchia | Quel pezzo si toglie dalla mappa; dopo 3 errori si chiude |

Ogni pezzo è già controllato con il suo hash all'arrivo: **una fonte parziale non può passare dati
falsi**, può solo far perdere tempo. Per questo le fonti parziali occupano al massimo metà dei posti,
finché ci sono fonti complete.

**Vale anche per chi è fermo.** Un download "in attesa di fonti" continua a offrire i suoi pezzi: due
persone con metà diverse si completano a vicenda, anche se la fonte originale non torna più.

Restano fuori i file privati (quelli con la chiave).

## 3. A download finito

La release entra nel catalogo, così sopravvive anche se chi l'ha pubblicata sparisce, e il numero di
fonti nella ricerca resta vero.

**Con un secondo pseudonimo**, usato solo per i download, che cambia ogni mese. Quello principale resta
per ciò che pubblichi tu. Se qualcuno collega a te lo pseudonimo di un mese, non vede gli altri.

**Quanti ne restano.** Ripubblicare gli stessi file con uno pseudonimo nuovo lo collegherebbe a quello
vecchio: l'elenco sarebbe identico. Quindi ogni pseudonimo tiene i suoi file e invecchia con loro. Ma
ognuno costa traffico a tutta la rete, per cui se ne tengono **al massimo 2**: quello del mese e quello di
prima. Quando ne comincia uno nuovo, ogni file di quello di prima riceve un giorno a caso nei 25 seguenti:

- se in quel momento ha almeno altre due fonti complete, esce dal catalogo;
- se è raro passa allo pseudonimo attuale, e lascia quello di prima da uno a tre giorni dopo, perché la
  sparizione dall'uno e la comparsa nell'altro non coincidano. È una piccola perdita di riservatezza, in
  cambio della sopravvivenza del file. Non resta mai fuori dal catalogo.

Se le altre fonti di un file uscito spariscono, il file torna. Finito il mese, quello di prima è vuoto e si
chiude. Uno pseudonimo nuovo comincia solo se c'è un download nuovo da metterci.

**Caselle postali separate.** Ogni pseudonimo ha la sua, che risponde solo per i suoi file. Se rispondesse
per tutto ciò che il nodo fornisce, basterebbe una domanda per collegarli. I registri dei propri pseudonimi
il nodo li tiene e li serve anche come copie, come fa con quelli di chiunque: se mancassero solo quelli, si
capirebbe di chi sono.

**Quando smette.** Se l'utente toglie il download dalla lista, sposta, cambia o cancella il file, o spegne la
funzione. Un file che non si trova più resta nel catalogo ancora mezz'ora, per i dischi esterni e di rete.

**Quando compare.** Non subito: a un momento a caso tra 6 e 24 ore dopo la fine. L'ora in cui un file
compare nel catalogo non deve dire quando l'hai scaricato. Nel frattempo lo fornisci già a chi lo
chiede, come durante il download.

### Cosa protegge davvero, e cosa no

- Gli pseudonimi di uno stesso nodo **si accendono e si spengono insieme**. Chi osserva la rete per
  settimane può sospettare che siano della stessa persona. Gli intervalli di due ore già in uso
  confondono, non cancellano.
- Il README oggi dice che i download **non** compaiono nel catalogo. Non sarà più vero con questa
  funzione attiva: va riscritto, tra i punti deboli.
- Un relay ostile può già oggi scoprire chi scarica un file, offrendolo. Diventa più facile, perché
  non deve più avere il file intero.
- Fornire un file è diverso dallo scaricarlo anche per la legge di molti Paesi. L'interruttore deve
  dirlo in modo neutro: "gli altri potranno scaricarlo da te".

### Chi aggiorna

Con gli aggiornamenti automatici molti riceverebbero questa funzione senza averla scelta. Quindi:

- vale **solo per i download cominciati dopo** aver accettato;
- alla prima apertura dell'interfaccia compaiono le **novità della versione**, con due pulsanti:
  - *Accetta tutto*: valgono le impostazioni predefinite;
  - *Vai a Impostazioni*: si apre la scheda con le voci nuove in evidenza, e vale ciò che si salva;
- finché non si sceglie, **le funzioni nuove restano spente** e Latens si comporta come prima. Le
  correzioni di difetti valgono subito. Su un server a cui nessuno apre l'interfaccia restano spente.

Il riquadro serve anche alle versioni future: ogni funzione che cambia cosa Latens fa per conto
dell'utente passa da qui. Chi installa da zero vede la stessa scelta al primo avvio.

## 4. Lo spazio sul disco: un difetto da correggere

Guardando il codice è venuto fuori che oggi **ogni file scaricato occupa il doppio**: resta nella
cartella dati di Latens e viene copiato in quella dei download. La prima copia non si cancella mai,
nemmeno con "Rimuovi".

Si risolve insieme: a download finito il file si **sposta** nella cartella dei download e da lì si
fornisce, come già succede per le cartelle condivise. All'aggiornamento si liberano le copie dei
download vecchi già completati, dopo aver controllato che il file esista.

Se cambi o cancelli il file, smetti di fornirlo.

**Scritto** nel ramo `versione-0.5.5` (`src/space.rs`, `src/app/disk.rs`). In più rispetto al previsto:

- *Rimuovi* cancella anche i pezzi di un download non finito; il file già completato resta;
- all'avvio si liberano anche le copie dei download tolti dalla lista con le versioni precedenti;
- se il file dell'utente manca o ha un'altra dimensione, la copia interna non si tocca.

Provato con nodi veri su Linux (31/12/2026), partendo da una 0.4.0: 160 MB di copia interna liberati al primo
avvio, file dell'utente intero. Su Windows passano le prove dello spostamento, anche con il file aperto.

## 5. I file delicati

In **Condivisi**, un riquadro *Dipendono da te*: i file di cui sei l'unica fonte completa conosciuta,
con da quanto tempo. Si calcola dal catalogo che hai già, senza traffico.

Se uno di questi sparisce dal disco:

> Eri l'unica fonte completa di **nome del file** e circa 10 download sono rimasti a metà.
> Puoi rimetterlo in condivisione?

- Non compare se il file è stato solo rinominato o spostato in un'altra cartella condivisa: si
  riconosce dall'hash.
- "Circa 10" sono le richieste servite nelle ultime 24 ore e non completate da te. Può contare due
  volte chi ha riprovato. Se è zero, la frase si ferma prima.
- Prima di togliere una condivisione dall'interfaccia, lo stesso avviso come conferma.

**Scritto** nel ramo `versione-0.5.5` (`src/app/depends.rs`). Contano anche le fonti spente ma non ancora
scadute dal catalogo, perché possono tornare.
Provato con nodi veri: l'unica fonte viene riconosciuta, e cancellato il file compare l'avviso.

## 6. Cosa si vede

- **Ricerca:** solo le fonti complete, come oggi.
- **Download:** "3 complete + 5 parziali".
- **Download completati:** un segno *in condivisione*, con la possibilità di toglierlo per quel file.
- **Impostazioni:** *Condividi quello che scarico*.

## 7. Prima di scrivere tutto: misurare

Ogni pseudonimo in più ha un registro, una testa riscritta ogni due ore e una casella postale. Al
banco, con 50 nodi e 2 ore per prova:

1. rete di oggi;
2. ogni nodo con 1 pseudonimo per i download;
3. ogni nodo con 3.

**Soglia proposta:** se con 3 il traffico di fondo cresce più del 20%, si scende a 2, o si aggiunge un
solo registro alla volta. La prova di lavoro (alcuni minuti di calcolo) si fa in anticipo, a bassa
priorità.

**Prima misura (31/12/2026)**, 50 nodi, 2 ore e mezza, MB al giorno per nodo (mediana, dopo la prima
mezz'ora), due reti diverse:

| Pseudonimi in più | Rete 1 | Rete 2 |
|---|---|---|
| 0 | 6716 | 5323 |
| 1 | 17949 | 16268 |
| 3 | 40161 | 39067 |

Molto oltre la soglia, ma non basta per decidere: comprende le prime copie dei registri (ogni copia, anche
di pochi KB, è riempita fino a 4 MiB), e con 3 la macchina di prova era satura. Si ripete con 30 nodi e più
ore, guardando solo l'ultima.

**Seconda misura (31/12/2026)**, 30 nodi, tre ore e un quarto, MB al giorno per nodo nell'ultima ora
(mediana): 4923-5029 senza pseudonimi in più, 16524-16957 con 1, 37332-38620 con 3. **Non valida.** Ogni
nodo copiava anche i registri dei propri pseudonimi, e leggendo la propria casella postale chiudeva il
record che teneva aperto: dal primo rinnovo la casella non si aggiornava più e il nodo rifaceva il percorso
anonimo ogni minuto (circa 55 volte all'ora invece di 2). I numeri della prima misura hanno lo stesso
difetto. Corretto alla radice in `control.rs`; il programma pubblicato non ne soffre, perché esclude sempre
il proprio pseudonimo. La misura si ripete.

**Terza misura (31/12/2026), valida.** 30 nodi, due ore e mezza, due reti diverse, ogni nodo con lo stesso
numero di pseudonimi in più e un download finito al giorno. Percorsi rifatti: circa 2-3 all'ora per pseudonimo,
come previsto. MB al giorno per nodo nell'ultima ora, media delle due reti:

| Pseudonimi in più | Mediana | Media | Media senza le copie dei registri (stima) |
|---|---|---|---|
| 0 | 5144 | 6932 | 6932 |
| 1 | 7164 (+39%) | 7864 (+13%) | +6% |
| 3 | 7499 (+46%) | 9629 (+39%) | +24% |

**La soglia del 20% con 3 è superata.** Due reti sole: tra l'una e l'altra lo stesso caso varia fino al 14%.

Il costo ha due parti:

- *le copie dei registri*. A ogni file aggiunto tutti gli altri copiano un aggiornamento di pochi KB, riempito
  fino a 4 MiB. Tra chi scarica, chi serve e i relay sono circa 17 MB per nodo per ogni aggiornamento, e
  cresce con il numero di persone: con 1000 persone e un download al giorno a testa, circa 17 GB al giorno per
  nodo. Vale già oggi per chi condivide file nuovi ogni giorno;
- *tutto il resto* (teste, caselle postali, percorsi): circa +6-8% per pseudonimo. È una stima, ottenuta
  togliendo le copie contate nell'ultima ora.

Il riempimento lo decide chi scarica (`padded_total` in `session.rs`): ridurlo per i soli registri non cambia
il protocollo e funziona anche con i nodi vecchi. Si perde questo: il relay distingue la copia di un registro
dal download di un file. Non vede quale registro.

**Deciso (31/12/2026):** registri riempiti a passi di 64 KB, 2 pseudonimi per nodo. Stima: circa +15%.

**Quarta misura (31/12/2026).** 30 nodi, due ore e mezza, tre reti diverse, registri riempiti a 64 KB. MB al
giorno per nodo nell'ultima ora, media delle tre reti:

| Pseudonimi in più | Mediana | Media |
|---|---|---|
| 0 | 4954 | 6797 |
| 2 | 5964 (+20%) | 8583 (+26%) |

**La stima era troppo bassa**, e la soglia del 20% è superata anche con 2. Con pochi nodi le copie dei registri
pesano poco: sono circa 2 all'ora per nodo. Il costo sta quasi tutto nel tenere aperto ogni pseudonimo (casella
postale, percorsi anonimi, testa): circa +13% l'uno, come nella terza misura. Il riempimento a 64 KB serve
quando i nodi e i file nuovi sono molti.

È il caso peggiore: tutti i nodi con due pseudonimi. Nel primo mese ne ha uno solo chi scarica, e nessuno chi
non scarica o non ha accettato.

**Deciso (31/12/2026):** si tengono 2 pseudonimi, accettando questo costo.

## 8. Deciso (30/12/2026)

- Riquadro delle novità con *Accetta tutto* e *Vai a Impostazioni*; prima della scelta non cambia niente.
- Pseudonimo dei download nuovo ogni mese, al massimo 2 per nodo (31/12/2026; prima erano 3).
- La sopravvivenza delle release ha la precedenza: alla scadenza i file rari passano allo pseudonimo di
  quel momento.

## 9. Due versioni

**0.5.0 — scambio mentre si scarica**

1. Pezzi: ordine per rarità, mappe, offerte parziali, anche da download fermi.
2. Riquadro delle novità e interruttore *Condividi quello che scarico*.
3. "3 complete + 5 parziali" in Download; README e modello delle minacce.
4. Prove: 1 fonte lenta e 10 che scaricano, con e senza; la fonte che si spegne quando ha dato in tutto
   poco più di una copia; mappe false; nodi vecchi e nuovi insieme.

**0.5.5 — il file resta disponibile dopo**

1. Misura del costo degli pseudonimi.
2. Il file finito resta in condivisione ed entra nel catalogo: secondo pseudonimo, attesa, scadenza.
3. Spazio: spostamento invece della copia, pulizia di quelle vecchie.
4. *Dipendono da te* e avviso per i file spariti.
5. README e modello delle minacce, di nuovo: i download compaiono nel catalogo.
