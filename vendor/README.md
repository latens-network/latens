# Vendored libraries

**veilid-core 0.6.0** (MPL-2.0, <https://gitlab.com/veilid/veilid>), unchanged except for the function
`serves_bootstrap` in `src/routing_table/routing_domains/routing_domain_detail_common.rs`, marked `LATENS PATCH`:
a node can act as an entry node when its UDP and TCP ports are reachable from outside, also through a router that
forwards them, even without IPv6 and without WebTransport, which only browsers use. The files `Cargo.lock` and
`public-api.txt`, not needed to build, were left out.

To update: copy the new version here, apply the same change, run `sim/testbed/ingressi.py`. If upstream
relaxes these conditions, delete the folder and the `[patch.crates-io]` section in the main `Cargo.toml`.
