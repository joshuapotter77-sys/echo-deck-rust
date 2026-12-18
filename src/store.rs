use crate::media::Track;
use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Semaphore;

#[derive(Clone)]
pub struct Store {
    path: PathBuf,
    slots: Arc<Semaphore>,
}

pub fn timestamp() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

impl Store {
    pub async fn open(path: PathBuf) -> Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let store = Self {
            path,
            slots: Arc::new(Semaphore::new(4)),
        };
        store
            .run(|db| {
                let tx = db.transaction()?;
                tx.execute_batch(include_str!("schema.sql"))?;
                tx.commit()?;
                Ok(())
            })
            .await?;
        Ok(store)
    }

    async fn run<T: Send + 'static>(
        &self,
        action: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let slot = self.slots.clone().acquire_owned().await?;
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            let mut db = Connection::open(path)?;
            db.busy_timeout(Duration::from_secs(3))?;
            action(&mut db)
        })
        .await?
    }

    pub async fn request(&self, guild: u64, track: Track) -> Result<()> {
        self.run(move |db| {
            if let Some((id, name)) = track.requester {
                db.execute("INSERT INTO media_stats (guild_id,user_id,display_name,songs_requested,total_duration,last_track,last_requested_at)
                    VALUES (?1,?2,?3,1,?4,?5,?6) ON CONFLICT(guild_id,user_id) DO UPDATE SET
                    display_name=excluded.display_name,songs_requested=songs_requested+1,
                    total_duration=total_duration+excluded.total_duration,last_track=excluded.last_track,last_requested_at=excluded.last_requested_at",
                    params![guild,id,name,track.duration,track.title,timestamp()])?;
            }
            Ok(())
        }).await
    }

    pub async fn played(&self, guild: u64, track: Track) -> Result<()> {
        self.run(move |db| {
            let (id, name) = track.requester.as_ref().map_or((None, None), |(id, name)| (Some(*id), Some(name.as_str())));
            db.execute("INSERT INTO play_history(guild_id,title,url,uploader,duration,requester_id,requester_name,played_at,auto_dj)
                VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![guild,track.title,(!track.attachment).then_some(&track.url),track.uploader,track.duration,id,name,timestamp(),id.is_none()])?;
            Ok(())
        }).await
    }

    pub async fn history(&self, guild: u64, user: Option<u64>) -> Result<Vec<String>> {
        self.run(move |db| {
            let mut query = db.prepare("SELECT title,requester_name,played_at,auto_dj,duration FROM play_history WHERE guild_id=?1
                AND (?2 IS NULL OR (requester_id=?2 AND auto_dj=0)) ORDER BY played_at DESC,id DESC LIMIT 10")?;
            let rows = query.query_map(params![guild,user], |row| {
                let title: String = row.get(0)?;
                let time: i64 = row.get(2)?;
                let duration: u64 = row.get(4)?;
                let name: Option<String> = row.get(1)?;
                let auto: bool = row.get(3)?;
                let who = if auto { "Auto-DJ" } else { name.as_deref().unwrap_or("Unknown requester") };
                Ok(format!("{} · {}:{:02} · {} · <t:{time}:R>", display(&title,80), duration/60, duration%60, display(who,40)))
            })?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        }).await
    }

    pub async fn stats(&self, guild: u64, user: Option<u64>) -> Result<Vec<String>> {
        self.run(move |db| {
            let mut query = db.prepare("SELECT display_name,songs_requested,total_duration,last_track FROM media_stats WHERE guild_id=?1
                AND (?2 IS NULL OR user_id=?2) ORDER BY songs_requested DESC,total_duration DESC,user_id LIMIT 10")?;
            let rows = query.query_map(params![guild,user], |row| {
                let name: String = row.get(0)?;
                let count: u64 = row.get(1)?;
                let elapsed: u64 = row.get(2)?;
                let last: Option<String> = row.get(3)?;
                let details = if user.is_some() {
                    format!(" · Last request: {}", display(last.as_deref().unwrap_or("None"), 80))
                } else { String::new() };
                Ok(format!("{} · {count} requests · {} min{details}", display(&name,40), elapsed/60))
            })?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        }).await
    }

    pub async fn favorites(&self, guild: u64, user: u64) -> Result<Vec<Track>> {
        self.run(move |db| {
            let mut query = db.prepare(
                "SELECT title,url,uploader,duration FROM favorites WHERE guild_id=?1 AND user_id=?2
                ORDER BY created_at DESC,id DESC LIMIT 100",
            )?;
            let rows = query
                .query_map(params![guild, user], read_track)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .await
    }

    pub async fn save(&self, guild: u64, user: u64, name: String, track: Track) -> Result<bool> {
        require_saved_link(&track)?;
        self.run(move |db| {
            Ok(db.execute("INSERT OR IGNORE INTO favorites (guild_id,user_id,display_name,title,url,uploader,duration,created_at)
                VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params![guild,user,name,track.title,track.url,track.uploader,track.duration,timestamp()])? > 0)
        }).await
    }

    pub async fn remove_favorite(&self, guild: u64, user: u64, url: String) -> Result<bool> {
        self.run(move |db| {
            Ok(db.execute(
                "DELETE FROM favorites WHERE guild_id=?1 AND user_id=?2 AND url=?3",
                params![guild, user, url],
            )? > 0)
        })
        .await
    }

    pub async fn playlists(&self, guild: u64, user: u64) -> Result<Vec<String>> {
        self.run(move |db| {
            let mut query = db.prepare("SELECT p.name,COUNT(t.id) FROM playlists p LEFT JOIN playlist_tracks t ON t.playlist_id=p.id
                WHERE p.guild_id=?1 AND p.user_id=?2 GROUP BY p.id ORDER BY p.created_at DESC,p.id DESC LIMIT 20")?;
            let rows = query.query_map(params![guild,user], |row| {
                Ok(format!("{} · {} tracks", display(&row.get::<_,String>(0)?,72), row.get::<_,u64>(1)?))
            })?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        }).await
    }

    pub async fn create_playlist(&self, guild: u64, user: u64, name: String) -> Result<bool> {
        self.run(move |db| {
            Ok(db.execute("INSERT OR IGNORE INTO playlists(guild_id,user_id,name,created_at) VALUES (?1,?2,?3,?4)",
                params![guild,user,name,timestamp()])? > 0)
        }).await
    }

    pub async fn playlist(&self, guild: u64, user: u64, name: String) -> Result<Vec<Track>> {
        self.run(move |db| {
            let id = playlist_id(db, guild, user, &name)?;
            let mut query = db.prepare(
                "SELECT title,url,uploader,duration FROM playlist_tracks
                WHERE playlist_id=?1 ORDER BY position,id LIMIT 100",
            )?;
            let rows = query
                .query_map([id], read_track)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .await
    }

    pub async fn add_playlist_track(
        &self,
        guild: u64,
        user: u64,
        name: String,
        track: Track,
    ) -> Result<bool> {
        require_saved_link(&track)?;
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let id = playlist_id(&tx,guild,user,&name)?;
            let (count, position): (u64, u64) = tx.query_row("SELECT COUNT(*),COALESCE(MAX(position),0)+1 FROM playlist_tracks WHERE playlist_id=?1", [id], |r| Ok((r.get(0)?,r.get(1)?)))?;
            if count >= 100 { bail!("That playlist already has 100 tracks."); }
            let rows = tx.execute("INSERT INTO playlist_tracks(playlist_id,position,title,url,uploader,duration,added_at)
                SELECT ?1,?2,?3,?4,?5,?6,?7 WHERE NOT EXISTS(SELECT 1 FROM playlist_tracks WHERE playlist_id=?1 AND url=?4)",
                params![id,position,track.title,track.url,track.uploader,track.duration,timestamp()])?;
            tx.commit()?;
            Ok(rows > 0)
        }).await
    }

    pub async fn remove_playlist_track(
        &self,
        guild: u64,
        user: u64,
        name: String,
        position: u64,
    ) -> Result<bool> {
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let id = playlist_id(&tx, guild, user, &name)?;
            let rows = tx.execute(
                "DELETE FROM playlist_tracks WHERE playlist_id=?1 AND position=?2",
                params![id,position],
            )?;
            if rows > 0 {
                tx.execute("UPDATE playlist_tracks SET position=position-1 WHERE playlist_id=?1 AND position>?2",
                    params![id,position])?;
            }
            tx.commit()?;
            Ok(rows > 0)
        })
        .await
    }

    pub async fn delete_playlist(&self, guild: u64, user: u64, name: String) -> Result<()> {
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let id = playlist_id(&tx, guild, user, &name)?;
            tx.execute("DELETE FROM playlist_tracks WHERE playlist_id=?1", [id])?;
            tx.execute("DELETE FROM playlists WHERE id=?1", [id])?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn autodj(&self, guild: u64) -> Result<bool> {
        self.run(move |db| {
            Ok(db
                .query_row(
                    "SELECT autodj_enabled FROM guild_settings WHERE guild_id=?1",
                    [guild],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(false))
        })
        .await
    }

    pub async fn set_autodj(&self, guild: u64, user: u64, enabled: bool) -> Result<()> {
        self.run(move |db| {
            db.execute("INSERT INTO guild_settings(guild_id,autodj_enabled,updated_by,updated_at)
                VALUES (?1,?2,?3,?4) ON CONFLICT(guild_id) DO UPDATE SET autodj_enabled=excluded.autodj_enabled,
                updated_by=excluded.updated_by,updated_at=excluded.updated_at",params![guild,enabled,user,timestamp()])?;
            Ok(())
        }).await
    }
}

fn playlist_id(db: &Connection, guild: u64, user: u64, name: &str) -> Result<i64> {
    db.query_row(
        "SELECT id FROM playlists WHERE guild_id=?1 AND user_id=?2 AND name=?3",
        params![guild, user, name],
        |row| row.get(0),
    )
    .optional()?
    .context("That playlist does not exist.")
}

fn read_track(row: &rusqlite::Row<'_>) -> rusqlite::Result<Track> {
    Ok(Track {
        title: row.get(0)?,
        url: row.get(1)?,
        uploader: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
        duration: row.get(3)?,
        requester: None,
        attachment: false,
    })
}

fn require_saved_link(track: &Track) -> Result<()> {
    if track.attachment {
        bail!("Temporary uploads cannot be saved.");
    }
    Ok(())
}

pub fn display(text: &str, max: usize) -> String {
    let text: String = text.chars().filter(|c| !c.is_control()).take(max).collect();
    text.chars()
        .flat_map(|c| {
            if "_*~|\x60>[]!\\()".contains(c) {
                [Some('\\'), Some(c)]
            } else {
                [Some(c), None]
            }
        })
        .flatten()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track() -> Track {
        Track {
            title: "Track".into(),
            url: "https://www.youtube.com/watch?v=abcdefgh123".into(),
            uploader: "Artist".into(),
            duration: 44,
            requester: Some((17, "Test Member".into())),
            attachment: false,
        }
    }

    #[tokio::test]
    async fn guild_and_member_data_stay_isolated() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("stats.db");
        // Create the same schema the Python player uses, before starting Rust.
        Connection::open(&path)
            .unwrap()
            .execute_batch(include_str!("schema.sql"))
            .unwrap();
        let db = Store::open(path.clone()).await.unwrap();
        db.request(10, track()).await.unwrap();
        db.played(10, track()).await.unwrap();
        assert_eq!(db.history(10, Some(17)).await.unwrap().len(), 1);
        assert!(db.history(11, Some(17)).await.unwrap().is_empty());
        assert!(db.history(10, Some(18)).await.unwrap().is_empty());
        assert!(db.save(10, 17, "Member".into(), track()).await.unwrap());
        assert!(!db.save(10, 17, "Member".into(), track()).await.unwrap());
        assert!(db.favorites(11, 17).await.unwrap().is_empty());
        assert!(db.favorites(10, 18).await.unwrap().is_empty());
        db.set_autodj(10, 17, true).await.unwrap();
        assert!(db.autodj(10).await.unwrap());
        assert!(!db.autodj(11).await.unwrap());
        let reader = Connection::open(path).unwrap();
        let count = reader
            .query_row(
                "SELECT songs_requested FROM media_stats WHERE guild_id=10 AND user_id=17",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn playlists_preserve_positions_and_owner_scope() {
        let folder = tempfile::tempdir().unwrap();
        let db = Store::open(folder.path().join("stats.db")).await.unwrap();
        let name = "Test Mix".to_owned();
        assert!(db.create_playlist(10, 17, name.clone()).await.unwrap());
        assert!(db
            .add_playlist_track(10, 17, name.clone(), track())
            .await
            .unwrap());
        assert!(!db
            .add_playlist_track(10, 17, name.clone(), track())
            .await
            .unwrap());
        assert!(db.playlist(10, 18, name.clone()).await.is_err());
        assert!(db.delete_playlist(11, 17, name.clone()).await.is_err());
        assert!(db
            .remove_playlist_track(10, 17, name.clone(), 1)
            .await
            .unwrap());
        assert!(db.playlist(10, 17, name.clone()).await.unwrap().is_empty());
        db.delete_playlist(10, 17, name.clone()).await.unwrap();
        assert!(db.playlist(10, 17, name).await.is_err());
    }
}
