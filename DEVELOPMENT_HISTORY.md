# Echo Deck Rust development history

These are newly created public recovery commits, not the original Git objects.
Stages follow recoverable Rust source evidence in order. The timestamps below
identify source-capture or original stage records, not production deployments.

| Evidence (UTC) | Rust stage | What survives |
| --- | --- | --- |
| 2026-12-18 05:12 | First voice prototype | Earliest recovered Rust gateway and voice prototype, still in one source file. |
| 2026-12-18 05:30 | Modular crate capture | Separated player, media, provider, SQLite, and interface code. |
| 2026-12-18 05:40 | Player and library integration | Later media resolution, attachments, interface and local storage changes. |
| 2026-12-18 05:53 | Player card and progress | Public-facing player card and progress changes, retaining the later player/library source. |
| 2026-12-18 05:55 | Standalone packaging | Standalone source matched the already-filtered previous stage; example configuration and packaging docs changed, not the surviving implementation. |
| 2026-12-18 | Setup documentation | Independent installation and testing notes. The Rust implementation did not change. |

The modular stage comes from a saved source snapshot between the first and
later Git stages. The recorded review capture matched the later player-card
stage byte-for-byte before filtering. The standalone code matched both saved
standalone source and the subsequent documentation-only stage.

Site-specific branding, absolute storage defaults, and production monitoring
were removed consistently where present. Synthetic rejection-test examples use
reserved or generic paths/domains. No credentials, account or test-server
identifiers, live data, infrastructure settings, compiled binaries, or private
Git history are included. The old Python repo and unrelated projects are not
part of this history. Earlier work without recoverable files is not represented.
Historical stages are for inspection and are not claimed as verified builds.
