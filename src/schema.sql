CREATE TABLE IF NOT EXISTS media_stats (
                guild_id INTEGER NOT NULL,
                user_id INTEGER NOT NULL,
                display_name TEXT NOT NULL,
                songs_requested INTEGER NOT NULL DEFAULT 0,
                total_duration INTEGER NOT NULL DEFAULT 0,
                last_track TEXT,
                last_requested_at INTEGER,
                PRIMARY KEY (guild_id, user_id)
            );

CREATE TABLE IF NOT EXISTS play_history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                guild_id INTEGER NOT NULL,
                title TEXT NOT NULL,
                url TEXT,
                uploader TEXT,
                duration INTEGER NOT NULL DEFAULT 0,
                requester_id INTEGER,
                requester_name TEXT,
                played_at INTEGER NOT NULL,
                auto_dj INTEGER NOT NULL DEFAULT 0
            );

CREATE INDEX IF NOT EXISTS
                idx_play_history_guild_played
            ON play_history (
                guild_id,
                played_at DESC
            );

CREATE TABLE IF NOT EXISTS favorites (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                guild_id INTEGER NOT NULL,
                user_id INTEGER NOT NULL,
                display_name TEXT NOT NULL,
                title TEXT NOT NULL,
                url TEXT NOT NULL,
                uploader TEXT,
                duration INTEGER NOT NULL DEFAULT 0,
                thumbnail TEXT,
                created_at INTEGER NOT NULL,
                UNIQUE (guild_id, user_id, url)
            );

CREATE INDEX IF NOT EXISTS idx_favorites_user
            ON favorites (
                guild_id,
                user_id,
                created_at DESC
            );

CREATE TABLE IF NOT EXISTS playlists (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                guild_id INTEGER NOT NULL,
                user_id INTEGER NOT NULL,
                name TEXT NOT NULL COLLATE NOCASE,
                created_at INTEGER NOT NULL,
                UNIQUE (guild_id, user_id, name)
            );

CREATE TABLE IF NOT EXISTS playlist_tracks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                playlist_id INTEGER NOT NULL,
                position INTEGER NOT NULL,
                title TEXT NOT NULL,
                url TEXT NOT NULL,
                uploader TEXT,
                duration INTEGER NOT NULL DEFAULT 0,
                thumbnail TEXT,
                added_at INTEGER NOT NULL
            );

CREATE INDEX IF NOT EXISTS idx_playlist_tracks
            ON playlist_tracks (
                playlist_id,
                position
            );

CREATE TABLE IF NOT EXISTS guild_settings (
                guild_id INTEGER PRIMARY KEY,
                autodj_enabled INTEGER NOT NULL DEFAULT 0,
                updated_by INTEGER,
                updated_at INTEGER
            );
