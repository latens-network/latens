# How Latens works

Technical overview of the protocol as of version 0.3.0. What it protects, and what it does not, is
summarised in the [README](../README.md); the full threat model is in
[`modello-minacce.md`](modello-minacce.md) (in Italian).

## Two planes

- **Control:** small messages (requests, negotiation, catalogue heads, relay directory) travel on a
  private [Veilid](https://veilid.com) network, through private routes of two hops.
- **Data:** files travel over [iroh](https://www.iroh.computer) (QUIC), always through one relay,
  never directly between the two parties. Connections to the relay use TLS 1.3 with the relay's
  identity key pinned; the content is encrypted end to end between the two parties.

Every application runs both: a full Veilid node and, if it can be reached from the Internet, a relay.

## Catalogue

Each pseudonym publishes a chain of signed blocks listing what it adds and removes: BLAKE3 hash,
size, kind, name and SHA-256. Only the head of the chain is kept in the Veilid DHT; blocks travel
like any other file. Every node copies the registers of the others into a local SQLite database,
within 25% of the available disk space, and **searches happen there**: no query leaves the computer.

Size, kind and SHA-256 belong to the source that declares them. Every downloaded piece is checked
against the BLAKE3 hash, and a file searched by SHA-256 is recomputed and discarded if it differs.

Blocks are only a few KB, and every node copies them all: since 0.5.5 their transfers are padded to steps of
64 KiB, not 4 MiB like files. The relay can tell that a register is being copied, not which one.

A node acting as a relay appears in the catalogue only at the start of a two-hour slot, together
with others, so that its pseudonym and its public IP do not appear at the same moment.

## A download

1. The requester sends a sealed request to the sources in the catalogue, or leaves it in a shared
   table where only those who know the file hash can read it.
2. A provider answers through a private route. Both commit to a random value, then reveal it: the
   relay is drawn from the two values, so neither party chooses it.
3. Both connect to that relay with one-time keys. Each sees the relay's address, not the other's.
4. The file arrives in 4 MiB pieces, from up to four sources by default, each over its own relay.
   Interrupted downloads resume from the pieces already held.

### Exchanging pieces while downloading

Since 0.5.0 a node that is downloading a file also watches the request table of that file, and answers with a
*partial offer*: the relays it knows and a map with one bit for every 4 MiB piece. Nothing is added to the
catalogue and no pseudonym is involved. It needs the user's consent, and is off until they choose.

- Pieces are numbered in the same way by everyone: the files in the order of the folder's index, without
  duplicates, each divided into 4 MiB blocks.
- The requester asks each partial source only for pieces it has, starting from those held by the fewest
  connected sources, in random order among equals. The last piece of a single file comes first, because it
  proves the true size.
- While a transfer is open the provider sends its updated map every 20 seconds.
- Partial sources take at most half of the places while a complete source is connected. A source that fails to
  deliver three promised pieces is dropped. False data is rejected piece by piece by the BLAKE3 check.
- A node that already has a complete source looks for other downloaders with a request of version 7, which
  complete sources ignore. Earlier versions ignore it too, and answer "busy" to a partial offer.
- Files above roughly 800 GB do not exchange pieces: the map would not fit in a message.

### Finished downloads

Since 0.5.5, and only with the user's consent, a node goes on providing a file it has finished downloading, for
as long as the file stays where it was saved, unchanged, and in the download list. At first it only answers in
the request table. After a random delay of 6 to 24 hours the file also enters the catalogue.

- It is listed under a **download pseudonym**: a separate identity with its own proof of work, register, head
  and mailbox. A new one starts about every month; a node keeps at most two, the current one and the previous.
- During the month each file of the previous pseudonym leaves it at a random moment. If at least two other
  complete sources are in the catalogue, it is no longer listed; otherwise it joins the current pseudonym
  and leaves the old one one to three days later. If the other sources disappear, it comes back.
- When a pseudonym has no files left it publishes an empty register and stays online one more day, so that
  the others stop counting it as a source; then it closes.
- Each mailbox answers only for the files of its own pseudonym, so that asking one about the files of another
  reveals nothing.
- After a start, the head of a download pseudonym is written up to 15 minutes after the main one. It carries
  no signed lists and no test-version markers.
- For everyone else these are ordinary pseudonyms: earlier versions need no change.

## Relay directory and dynamic IPs

Every reachable node is a relay. It signs an announcement (URL, bandwidth limit, private route
for reachability checks) with a dedicated relay identity, separate from the catalogue pseudonym so
a relay's IP is not linked to what that node shares, and carrying an identity proof of work. The
announcement is served by the relay itself, stored in a DHT record only that relay can write, and
hinted in a shared index. New relays ask others to connect back before they are used.

Each node keeps its own persistent book of the relays it has verified; overwriting the shared
index removes nothing from it. Relays seen for less than 3 days take at most a third of the
working list, with limits per network. A node without history starts from the entry servers in
its settings: the default list can be replaced entirely, and a relay is considered long-standing
only if most of the entry relays consulted say so. Details in [`progetto-rubrica-relay.md`](progetto-rubrica-relay.md) (in Italian). In the
negotiation the provider sends its list, the requester answers with the relays both
know, and the relay is drawn among those. A party rejects a common list that does not cover at
least half of its own: neither side can narrow the draw to relays it controls (at most it doubles
its odds). The hosting node reaches its own relay through localhost, so no NAT loopback is needed.

## Entry nodes

A node joins the message network through entry nodes. A new installation only has the known ones, listed in the
app: ordinary nodes, tried before being added, and the list can be replaced in the settings.

Every node that can be reached from outside becomes an entry node by itself, with no setting, even if its address
changes now and then:

1. it asks its own message port what a newcomer would ask. Veilid answers only if other nodes have already
   found that port reachable. If it does, the relay of the same node serves a signed declaration
   (`GET /latens-entry`);
2. every node reads the declaration from the relays it has verified, repeats the test from outside, and
   remembers (`ingressi.json`) only the entry nodes that answered. Nobody decides for the others, and an entry
   node can only declare its own address;
3. at start-up it uses up to eight remembered entry nodes, picked at random from different networks, together
   with at least four known ones: false entry nodes cannot isolate it on their own. Long-standing nodes come
   first and recent ones are at most a third. As for relays, a node judges by what it has seen, and a newcomer
   by what most of the known relays say. At most two are remembered
   per network (/16, or /32 for IPv6), and they are forgotten after a week of silence.

Nodes that do not know the page ignore it. The signature covers the bytes as received, so later versions can add
fields, and the page has room for endorsements by other nodes, unused today: a future version can require them
without breaking the older ones.

Catalogue pseudonyms carry the same identity proof of work. Requests are removed from the request
table when a round ends.

## Saturated relays and relay switching

A relay with a total bandwidth cap measures the traffic it is actually relaying (other services on
the same machine do not count: the cap itself already bounds the relay's share of the line) and
refuses new connections with `503` while it uses at least 90% of the cap; reachability checks
(`GET /ping`) are always answered. Load data is never published: a relay can only exclude itself,
never attract traffic.

The draw yields a full order of the common relays, not just one. The provider walks it: a
saturated relay, or one where the requester does not show up within 45 s, is skipped and the
requester is told over Veilid (`Call::Switch`). The requester asks for a switch by closing the
connection with a dedicated code when a 4 MiB piece is stuck for 45 s. At most three relays are
tried per pair, always in the drawn order, so neither side can steer the transfer to a relay of
its choice. Slowness alone is handled by multi-source downloading, not by switching.

## Folders and private shares

A published folder is an iroh-blobs collection: an index blob (file hashes plus relative names)
and the files themselves. It gets one catalogue entry of kind "folder" (the kind is signed).
The requester fetches the index from the first provider that connects, asks each provider-side
blob for its verified size, then downloads every piece of every file from all sources through the
shared queue; interrupted downloads resume per piece. On export, every name is rebuilt as a safe
relative path (no `..`, no absolute paths or drive letters). When a published folder changes it
gets a new hash and the old version stops being served and announced.

A private share is an encrypted copy of a file (BLAKE3 keyed stream, fresh random key), never
announced. The code `latens:<hash>#<key>` carries where to find it and how to open it; the two
halves can travel on different channels. The encrypted header holds the original file name and
lets a wrong key be detected. Integrity comes from the content hash itself.

## Contribution tokens and upload queue

Nodes that contribute get ahead in upload queues without revealing who they are. Every verified
relay holds a weekly RSA-2048 issuing key (its current and previous public keys are in its
directory announcement). When a relay verifies that another node is reachable, it blind-signs
up to ten tokens for it (RFC 9474, SHA-384/PSS randomized), at most once per 50 minutes per /24
(IPv6: /48): uptime earns tokens, many nodes on one network do not.

A provider has a limited number of upload slots for everything it serves. When they are full,
its offer says so; the requester answers with a token, which the provider verifies against the
directory key, checks against a per-issuer hourly cap, and marks as spent in a DHT record derived
from the token (each token works once network-wide). Requests with a valid token are served
before the others; requests without one still wait their turn, they are never refused. The
issuer cannot link a spent token to the node it was issued to.

## Source layout

| Path | What |
| --- | --- |
| `src/` | `latens` crate: pure protocol (messages, commit-reveal, relay selection, sealed requests) |
| `crates/latens-node/` | The node: control plane, data plane, catalogue, web interface, command line |
| `sim/` | Network model and test bench with real nodes |
| `spikes/` | Early feasibility experiments |
| `docs/` | Design documents, mostly in Italian |

## Command line

`latens app` runs the full node; `latens --help` lists every command.

```text
latens demo --size-mb 256 --providers 3    # whole flow in one process, no network needed
latens app --headless --data DIR           # full node on a server
latens open                                # opens the interface of the running node
latens search --data DIR "words to find"   # searches the local catalogue kept by that node
latens share-private FILE                  # prints latens:<hash>#<key>, not announced
latens get-code CODE --out DIR             # downloads and decrypts a private share
latens relay --public-url http://IP:3340 --announce   # relay only
latens bootstrap --public-host IP          # entry node only, for servers with limited traffic
```
