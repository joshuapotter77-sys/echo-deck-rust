# Echo Deck Rust

A standalone Rust preview of Echo Deck, a self-hosted Discord music bot. This is
source code for evaluation, not a stable release or a hosted service. Use a
separate Discord application, a test server you administer, and a fresh local
database when evaluating it. No credentials, server data, or binaries are
included.

## Prerequisites

- Rust and Cargo. The manifest declares Rust 1.95 or later; the minimum version
  has not been verified on this preview.
- A C/C++ toolchain, CMake, and pkg-config. On a Debian-based development host,
  install the equivalents of build-essential, cmake, and pkg-config.
- FFmpeg and yt-dlp available on PATH. Follow yt-dlp's documentation for any
  required JavaScript runtime.

Build and run the offline test suite from the repository root:

~~~sh
cargo build --release --locked
cargo test --locked
~~~

## Configure a private test bot

1. Create a bot in the Discord Developer Portal for a test server you administer.
   Invite it with the bot and applications.commands scopes. Grant only the
   permissions it needs in test channels: View Channel, Send Messages, Embed
   Links, Connect, and Speak.
2. Copy .env.example to .env and keep that file private. Set DISCORD_BOT_TOKEN
   and DISCORD_TEST_GUILD_ID for your own test application and server. Keep
   DISCORD_SYNC_GLOBAL set to 0 so startup does not register global commands.
3. Leave ECHO_DECK_STATS_DB set to a new writable local path. Do not point the
   preview at a production database. Do not run multiple instances with the
   same bot token.
4. Run ./target/release/echo-deck-rs on Unix or
   .\target\release\echo-deck-rs.exe on Windows. Check for a Discord gateway
   ready message, then try /help, /play, /player, and /library in the test server.

The volume and play queues are in memory. Favourites, playlists, history and
Auto-DJ settings use local SQLite storage. External providers and voice are
dependent on the environment. Live Discord playback and full Python feature
parity have not been verified for this standalone preview. Keep your stable
installation and data separate.
