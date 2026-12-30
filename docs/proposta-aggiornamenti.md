# Proposta: aggiornamento automatico con pacchetti firmati

Stato: **approvata il 30/12/2026**. Fase 1 conclusa; il resto è da scrivere.

## 1. Perché serve

Oggi Latens avvisa che c'è una versione nuova guardando quella dichiarata dagli altri nodi, senza
contattare siti. Installarla resta un lavoro manuale. Con pochi nodi va bene; con nodi di molte
persone, una parte resterebbe indietro per mesi e ogni modifica al protocollo dovrebbe tenerne conto.

È anche la funzione più pericolosa da sbagliare: **chi controlla gli aggiornamenti può far
eseguire un programma qualsiasi su tutti i nodi**. Per questo la proposta parte da lì.

## 2. Cosa deve reggere

| Pericolo | Difesa |
|---|---|
| Un sito, un relay o un nodo consegna un pacchetto falso | Attestazione di GitHub, controllata prima di installare |
| Qualcuno sostituisce i file di una versione già uscita | Versioni immutabili su GitHub |
| Qualcuno entra nell'account e pubblica una versione malevola | Almeno 24 ore di attesa e blocco con il codice di emergenza. **Difesa parziale**: vedi sezione 3 |
| Un nodo annuncia una versione inesistente | L'annuncio non basta: serve il manifesto attestato |
| Si ripropone una versione vecchia con un difetto noto | Si installa solo una versione superiore a quella in uso |
| Si nasconde l'aggiornamento o un blocco a un nodo | Il manifesto si chiede a più relay; se altri nodi dichiarano una versione che non si riesce a ottenere, la scheda Stato lo dice |
| La versione nuova ha un difetto | Canale di prova (sezione 5) e ritorno automatico alla precedente (sezione 7) |
| Tutti i nodi ripartono insieme e la rete si ferma | Ogni nodo aspetta un tempo a caso (sezione 6) |

Le idee vengono da [The Update Framework](https://theupdateframework.io/security/), in forma ridotta.

## 3. Chi garantisce

**GitHub, senza chiavi da custodire.** La compilazione produce per ogni pacchetto
un'[attestazione](https://docs.github.com/en/actions/concepts/security/artifact-attestations): dice
da quale repository, istruzioni e commit è nato, è firmata con una chiave usa e getta e finisce
in un registro pubblico. Latens accetta solo attestazioni del repository del progetto e delle sue
istruzioni di pubblicazione. L'attestazione dice **da dove viene** un pacchetto, non che sia buono.

**Un codice di emergenza di 24 parole**, scritto su carta in due copie e mai conservato su un
computer. Il programma ne contiene solo la parte pubblica. Serve soltanto a:

- bloccare una versione;
- ridurre l'attesa da 24 a 6 ore per una correzione urgente;
- cambiare repository ammesso, o il codice stesso.

Senza il foglio gli aggiornamenti normali continuano. Per averne uno nuovo bisogna però che gli
utenti installino a mano una versione, una volta. Chi lo trovasse potrebbe bloccare gli
aggiornamenti o spostarli su un altro repository: va custodito come le chiavi di casa.

**Cosa resta scoperto**, da scrivere nel README: chi prende il controllo dell'account può
pubblicare una versione malevola e, se nessuno se ne accorge in tempo, i nodi la installano.
Riducono il rischio:

- verifica in due passaggi con passkey o chiave fisica per chi può pubblicare;
- la pubblicazione è visibile: tutti i nodi mostrano la versione in arrivo prima di installarla;
- l'aggiornamento automatico si può **disattivare**;
- repository ammesso e codice di emergenza si possono **sostituire** nelle impostazioni: chi fa
  una propria versione di Latens usa i suoi;
- con altri contributori, l'approvazione di almeno due persone per pubblicare.

La firma riconosciuta da Windows è un'altra cosa e toglie l'avviso di SmartScreen. La
[SignPath Foundation](https://signpath.org/) la offre gratis ai progetti open source e come editore
risulta la fondazione, non una persona. Da chiedere a parte; non blocca questo lavoro.

## 4. Da dove si scarica

1. **Accorgersene:** come oggi, dalla versione dichiarata dagli altri nodi.
2. **Il manifesto:** lo servono i relay verificati, con una pagina (`GET /latens-update`) che contiene
   manifesto, attestazione ed eventuali ordini di emergenza. Pochi KB, nessun sito contattato.
3. **Il pacchetto:** dalla pagina delle versioni su GitHub, controllando dimensione e hash.

Il punto 3 mostra a GitHub l'IP di chi aggiorna, come già succede a chi scarica Latens la
prima volta. In un secondo momento il pacchetto può viaggiare sulla rete di Latens, con GitHub
come riserva: i file parziali lo renderebbero molto efficiente. Non da subito, perché un difetto
nei trasferimenti impedirebbe di distribuire la sua correzione.

## 5. Prima chi vuole provare, poi tutti

| Canale | Chi | Cosa riceve |
|---|---|---|
| **Stabile** (predefinito) | Tutti | Solo versioni già provate |
| **Prova** | Chi attiva *Ricevi anche le versioni di prova* | Ogni versione appena uscita, e poi le stabili |

1. Si crea il tag: GitHub compila e pubblica come **versione di prova**. La ricevono solo i volontari.
2. Resta in prova **almeno 7 giorni**. Un difetto grave si corregge con un numero nuovo
   (0.4.0 → 0.4.1), sempre in prova.
3. Se va bene, chi pubblica la **promuove** con un'azione su GitHub, che produce un nuovo manifesto
   attestato per il canale stabile. Le 24 ore e i 3 giorni della sezione 6 partono da qui.

**I pacchetti promossi sono gli stessi file già provati**: non si ricompila niente. Alcuni numeri
non arriveranno mai al canale stabile, ed è normale.

**Come si capisce se va bene.** Latens non manda statistiche a nessuno. Bastano due cose:

- quanti nodi hanno la versione di prova, già visibile a tutti perché ogni nodo che pubblica
  dichiara la propria;
- un nodo di prova tornato alla versione precedente dichiara quale versione è fallita, senza il
  motivo. Il dettaglio lo racconta chi vuole, con una segnalazione su GitHub.

L'impostazione dice chiaramente che le versioni di prova possono avere difetti e che i nodi che
pubblicano dichiarano di usarle. È sconsigliata a chi ha un solo nodo e ci tiene.

**Un vincolo trovato nel codice.** Fino alla 0.3.2 l'avviso di versione nuova compare quando almeno
metà dei nodi accesi ne dichiara una superiore. In una rete piccola, pochi nodi di prova lo farebbero
comparire a tutti. I nodi di prova dichiareranno quindi nel campo di sempre l'ultima stabile e in un
campo aggiuntivo, che le versioni vecchie ignorano, quella che usano davvero.

## 6. Quando si installa

- Nessun nodo installa nelle prime **24 ore** dal manifesto; poi ognuno sceglie un momento a caso
  entro **3 giorni**. Per una correzione urgente, con il codice di emergenza, si parte dopo 6 ore.
  L'ora è quella del registro pubblico, che chi pubblica non può retrodatare.
- I nodi di prova aspettano 6 ore.
- Aspetta che non ci siano trasferimenti in corso, al massimo per un giorno; poi procede: i
  download riprendono da dove erano.
- La scheda Stato dice cosa succederà e quando, con "Aggiorna ora" e "Rimanda".

Impostazione **Aggiornamenti**: *Automatici* (predefinito sui computer) · *Avvisami soltanto*
(predefinito sui server) · e, a parte, *Ricevi anche le versioni di prova*.

## 7. Se qualcosa va storto

La versione precedente resta sul disco. Dopo l'aggiornamento il programma nuovo deve restare in
piedi e, se prima il nodo era in rete, rientrarci entro 15 minuti. Se non ci riesce, o se si chiude
tre volte di seguito, torna la precedente e quella versione non si riprova. Una mancanza di
Internet non conta come errore.

Vincolo per chi sviluppa: una versione nuova deve lasciare i dati leggibili a quella
precedente, oppure salvarne una copia prima di convertirli.

## 8. Sistema per sistema

| Sistema | Come |
|---|---|
| Windows, con installer | Installer in modo silenzioso: è per utente, non chiede diritti di amministratore |
| Windows, zip | Sostituzione dei due programmi nella cartella |
| macOS | Sostituzione dell'app, se la cartella è scrivibile; altrimenti avviso. Da provare: macOS non è ancora stato provato affatto |
| Linux, AppImage | Sostituzione del file |
| Linux, .deb e .rpm | Il servizio gira senza privilegi e **non deve** poter cambiare il proprio programma. Un timer di sistema separato esegue `latens update` come amministratore, con gli stessi controlli. Si attiva con un comando |
| Linux, binario copiato a mano | `sudo latens update`, oppure lo stesso timer |

Sui server propongo quindi *Avvisami soltanto* di default, e il timer per chi lo vuole.

## 9. Fasi

1. **Prova di fattibilità: riuscita** (30/12/2026, ramo `prova/attestazioni`). I pacchetti di tutti i
   sistemi sono stati attestati da GitHub e controllati, su Linux e Windows, con
   [`sigstore-verify`](https://docs.rs/sigstore-verify) (Rust, Apache-2.0) senza alcuna connessione,
   in meno di 0,1 secondi l'uno. Rifiutati: un bit cambiato, repository diverso, ref che non è un
   tag di versione, attestazione troncata o senza registro pubblico.
   Sigstore rinnova le proprie chiavi qualche volta l'anno: l'elenco firmato pesa 14 KB, si
   verifica da file locali e scade dopo circa 7 giorni, quindi i relay lo riscaricano ogni 2–3
   giorni. Resta da provare un cambio vero delle chiavi di Sigstore.
2. **Scritta** (30/12/2026, ramo `aggiornamenti`) e provata su GitHub con Windows, macOS,
   programma copiato a mano, AppImage e .deb, .deb e .rpm. Il manifesto è attestato una
   prima volta alla compilazione (`release.yml`, canale di prova) e una seconda, identico, alla
   promozione (`promote.yml`, canale stabile): un nodo sul canale stabile le pretende tutte e due.
   `latens update` controlla, installa nel modo giusto per ogni sistema e fa ripartire il nodo; se
   il programma nuovo non si avvia torna quello di prima (non con .deb e .rpm). I documenti dei
   canali e gli ordini di emergenza stanno nel ramo `updates`. `latens emergency` crea il codice
   e firma gli ordini, che `emergency.yml` pubblica.
3. **Scritta e provata** (30/12/2026). I relay leggono GitHub e il sito di Sigstore ogni tre ore circa e servono
   quello che hanno verificato (`/latens-update`, con un'impronta per non riscaricarlo uguale); gli
   altri nodi lo chiedono a tre relay a caso ogni sei ore. Impostazioni e riquadro in Stato.
4. **Scritta e provata** (30/12/2026). Installazione automatica, controllo dopo l'aggiornamento e ritorno alla
   versione precedente su Windows, macOS, AppImage e programmi copiati a mano. Con .deb e .rpm un
   timer di sistema, spento finché non lo si attiva; lì il ritorno automatico non c'è.
5. Prove: aggiornamento vero su GitHub per ogni sistema; al banco, rete che si aggiorna a poco a
   poco, nodi di prova e stabili insieme, versione difettosa che torna indietro; manifesti falsi,
   vecchi o troncati; blocco di emergenza.

Con le versioni immutabili i file non si possono aggiungere dopo: la pubblicazione deve aspettare
tutti i sistemi, compreso macOS, che oggi può arrivare più tardi.

La prima versione con questa funzione va ancora installata a mano. Le versioni precedenti
continuano a funzionare.

## 10. Deciso

Il 30/12/2026: almeno 7 giorni di prova prima di promuovere; i nodi di prova dichiarano
pubblicamente la versione fallita; automatici sui computer e avviso sui server; pacchetto da
GitHub all'inizio; attesa di 24 ore e poi fino a 3 giorni, 6 ore se urgente.
