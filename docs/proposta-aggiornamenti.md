# Proposta: aggiornamento automatico con pacchetti firmati

Stato: **da discutere** (30 dicembre 2026). Nessun codice scritto.

## 1. Perché serve

Oggi Latens avvisa che c'è una versione nuova guardando quella dichiarata dagli altri nodi, senza
contattare siti. Installarla resta un lavoro manuale. Con pochi nodi va bene; con nodi di molte
persone, una parte resterebbe indietro per mesi e ogni modifica al protocollo dovrebbe tenerne conto.

È anche la funzione più pericolosa da sbagliare: **chi controlla gli aggiornamenti può far
eseguire un programma qualsiasi su tutti i nodi**. Per questo la proposta parte da lì.

## 2. Cosa deve reggere

| Pericolo | Difesa |
|---|---|
| Qualcuno prende l'account GitHub e pubblica un pacchetto falso | La firma si fa con una chiave che **non sta su GitHub** |
| La chiave viene rubata | La chiave principale, tenuta scollegata, la sostituisce; più avanti, una soglia di più firme (sezione 3). Le versioni già installate nel frattempo restano un danno |
| Un nodo malevolo annuncia una versione inesistente | L'annuncio non basta: serve il manifesto firmato |
| Si ripropone una versione vecchia con un difetto noto | Si installa solo una versione superiore a quella in uso |
| Si nasconde l'aggiornamento a un nodo | Se più nodi dichiarano una versione che non si riesce a ottenere, la scheda Stato lo dice |
| La versione nuova non parte o non entra in rete | Ritorno automatico alla precedente (sezione 6) |
| Tutti i nodi ripartono insieme e la rete si ferma | Ogni nodo aspetta un tempo a caso (sezione 5) |

Le idee vengono da [The Update Framework](https://theupdateframework.io/security/), in una forma
ridotta: un solo programma, pochi file, un solo manifesto.

## 3. La firma, e chi la fa

Ogni versione ha un **manifesto**: versione, canale (stabile o beta), data, nome, dimensione e
hash di ogni pacchetto. Il manifesto è firmato (Ed25519); il programma contiene le chiavi
pubbliche ammesse e quante firme servono. Senza firme sufficienti non si installa niente.

| Opzione | Pro | Contro |
|---|---|---|
| **A. Chiave su GitHub** (firma la compilazione) | Nessun lavoro in più | Chi entra nell'account firma: la firma non protegge da nulla di serio |
| **B. Una chiave, fuori da GitHub** | Semplice, protegge dal furto dell'account | Una persona sola decide per tutti; persa la chiave, fine degli aggiornamenti |
| **C. Più chiavi, soglia M su N** | Nessuno decide da solo; una chiave persa o rubata si sostituisce | Servono più persone fidate, che oggi non ci sono |

**Proposta: C, partendo da due chiavi con compiti diversi.**

- La **chiave delle versioni** firma i manifesti e si usa a ogni pubblicazione.
- La **chiave principale** resta scollegata da Internet e serve solo a cambiare l'elenco delle
  chiavi ammesse e la soglia. Se la prima viene rubata o persa, la principale la sostituisce; chi
  ruba la prima non può escludere la principale.

Appena ci sono altri contributori si passa, per entrambi i compiti, a 2 su 3 o 3 su 5: basta un
nuovo elenco firmato dalla chiave principale e nessuno deve reinstallare. Chi rubasse la chiave
principale controllerebbe invece tutto: per questo non va mai su un computer in rete.

Finché la soglia è 1, chi ha la chiave ha un potere che gli altri non hanno. Va scritto nel README
tra i punti deboli. Lo limitano tre cose:

- l'aggiornamento automatico si può **disattivare**;
- l'elenco delle chiavi ammesse si può **sostituire** nelle impostazioni, come i server di ingresso:
  chi fa una propria versione di Latens usa le sue;
- il codice è pubblico e i pacchetti nascono da GitHub: chiunque può confrontare gli hash.

Firmare è un comando (`latens sign-release v0.4.0`): scarica i pacchetti pubblicati, mostra
gli hash, chiede la password della chiave e produce il manifesto da allegare alla versione.
**Finché non si firma, nessun nodo si aggiorna**: è anche il tempo per provare i pacchetti.

La firma riconosciuta da Windows è un'altra cosa e toglie l'avviso di SmartScreen. La
[SignPath Foundation](https://signpath.org/) la offre gratis ai progetti open source e come editore
risulta la fondazione, non una persona. Da chiedere a parte; non blocca questo lavoro.

## 4. Da dove si scarica

1. **Accorgersene:** come oggi, dalla versione dichiarata dagli altri nodi.
2. **Il manifesto:** lo servono i relay verificati, con una pagina firmata come quella dei nodi di
   ingresso (`GET /latens-update`). Pochi KB, nessun sito contattato.
3. **Il pacchetto:** dalla pagina delle versioni su GitHub, controllando dimensione e hash.

Il punto 3 mostra a GitHub l'IP di chi aggiorna, come già succede a chi scarica Latens la
prima volta. In un secondo momento il pacchetto può viaggiare sulla rete di Latens, con GitHub
come riserva: i file parziali lo renderebbero molto efficiente. Non da subito, perché un difetto
nei trasferimenti impedirebbe di distribuire la sua correzione.

## 5. Quando si installa

- Ogni nodo sceglie un ritardo a caso fino a **3 giorni** dalla data del manifesto. Per correzioni
  urgenti il manifesto può ridurlo a 6 ore.
- Aspetta che non ci siano trasferimenti in corso, al massimo per un giorno; poi procede: i
  download riprendono da dove erano.
- La scheda Stato dice cosa succederà e quando, con "Aggiorna ora" e "Rimanda".

Impostazione **Aggiornamenti**: *Automatici* · *Avvisami soltanto* · e, a parte, *Ricevi anche le
versioni di prova*.

## 6. Se qualcosa va storto

La versione precedente resta sul disco. Dopo l'aggiornamento il programma nuovo deve restare in
piedi e, se prima il nodo era in rete, rientrarci entro 15 minuti. Se non ci riesce, o se si chiude
tre volte di seguito, torna la precedente e quella versione non si riprova. Una mancanza di
Internet non conta come errore.

Vincolo per chi sviluppa: una versione nuova deve lasciare i dati leggibili a quella
precedente, oppure salvarne una copia prima di convertirli.

## 7. Sistema per sistema

| Sistema | Come |
|---|---|
| Windows, con installer | Installer in modo silenzioso: è per utente, non chiede diritti di amministratore |
| Windows, zip | Sostituzione dei due programmi nella cartella |
| macOS | Sostituzione dell'app, se la cartella è scrivibile; altrimenti avviso. Da provare: macOS non è ancora stato provato affatto |
| Linux, AppImage | Sostituzione del file |
| Linux, .deb e .rpm | Il servizio gira senza privilegi e **non deve** poter cambiare il proprio programma. Un timer di sistema separato esegue `latens update` come amministratore, con gli stessi controlli. Si attiva con un comando |
| Linux, binario copiato a mano | `sudo latens update`, oppure lo stesso timer |

Sui server propongo quindi *Avvisami soltanto* di default, e il timer per chi lo vuole.

## 8. Fasi

1. Manifesto, chiavi, comando per firmare, verifica; `latens update` a mano su tutti i sistemi.
2. Distribuzione del manifesto dai relay, ritardo a caso, impostazioni e scheda Stato.
3. Installazione automatica e ritorno alla versione precedente, un sistema alla volta: Windows,
   Linux, poi macOS.
4. Prove: aggiornamento vero su GitHub per ogni sistema; al banco, rete che si aggiorna a poco a
   poco e versione difettosa che deve tornare indietro; manifesti falsi, vecchi o troncati.

La prima versione con questa funzione va ancora installata a mano. Le versioni precedenti
continuano a funzionare.

## 9. Da decidere

1. **Chiavi:** opzione C partendo da due chiavi con compiti diversi? Dove si custodisce la principale?
2. **Predefinito sui computer:** *Automatici* o *Avvisami soltanto*?
3. **Pacchetto da GitHub** all'inizio, e dalla rete di Latens più avanti?
4. **Ritardo massimo** di 3 giorni, 6 ore se urgente?
