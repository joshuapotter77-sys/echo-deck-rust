use crate::{
    media::{self, Track},
    store::Store,
    Data,
};
use anyhow::{bail, Context, Result};
use rand::seq::SliceRandom;
use serenity::{
    all::{ChannelId, Context as DiscordContext, GuildId},
    async_trait,
};
use songbird::{tracks::TrackHandle, Event, EventContext, EventHandler, TrackEvent};
use std::{
    collections::VecDeque,
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::sync::Mutex;

pub const MAX_QUEUE: usize = 50;

pub struct Playing {
    pub track: Track,
    pub handle: TrackHandle,
    generation: u64,
    buffered: bool,
    pub paused: bool,
}

pub struct Player {
    pub current: Option<Playing>,
    pub upcoming: VecDeque<Track>,
    pub volume: u8,
    pub repeating: bool,
    pub autodj: bool,
    generation: u64,
    station: Option<Track>,
    related: VecDeque<String>,
}

impl Default for Player {
    fn default() -> Self {
        Self {
            current: None,
            upcoming: VecDeque::new(),
            volume: 100,
            repeating: false,
            autodj: false,
            generation: 0,
            station: None,
            related: VecDeque::new(),
        }
    }
}

impl Player {
    pub fn shuffle(&mut self) {
        self.upcoming.make_contiguous().shuffle(&mut rand::rng());
    }

    pub fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.upcoming.clear();
        self.repeating = false;
        self.station = None;
        self.related.clear();
        if let Some(playing) = self.current.take() {
            let _ = playing.handle.stop();
        }
    }
}

pub async fn state(data: &Data, guild: GuildId) -> Arc<Mutex<Player>> {
    data.players.lock().await.entry(guild).or_default().clone()
}

pub struct Voice {
    pub discord: DiscordContext,
    pub guild: GuildId,
    channel: ChannelId,
    player: Weak<Mutex<Player>>,
    store: Store,
    http: reqwest::Client,
}

impl Voice {
    pub fn new(
        discord: &DiscordContext,
        data: &Data,
        guild: GuildId,
        channel: ChannelId,
        player: &Arc<Mutex<Player>>,
    ) -> Self {
        Self {
            discord: discord.clone(),
            guild,
            channel,
            player: Arc::downgrade(player),
            store: data.store.clone(),
            http: data.http.clone(),
        }
    }

    async fn play(
        self: &Arc<Self>,
        state: &mut Player,
        track: Track,
        input: songbird::input::Input,
        buffered: bool,
    ) -> Result<()> {
        let manager = songbird::get(&self.discord)
            .await
            .context("Voice is unavailable.")?;
        let call = manager
            .get(self.guild)
            .context("The voice session has ended.")?;
        let mut call = call.lock().await;
        if call.current_channel() != Some(self.channel.into()) {
            bail!("The voice channel changed.");
        }
        let handle = call.play_only_input(input);
        handle.set_volume(f32::from(state.volume) / 100.0)?;
        state.generation = state.generation.wrapping_add(1);
        let generation = state.generation;
        handle.add_event(
            Event::Track(TrackEvent::End),
            TrackFinished {
                voice: self.clone(),
                generation,
                failed: false,
            },
        )?;
        handle.add_event(
            Event::Track(TrackEvent::Error),
            TrackFinished {
                voice: self.clone(),
                generation,
                failed: true,
            },
        )?;
        state.current = Some(Playing {
            track,
            handle,
            generation,
            buffered,
            paused: false,
        });
        Ok(())
    }

    async fn advance(self: &Arc<Self>, state: &mut Player) -> Result<()> {
        while let Some(track) = state.upcoming.pop_front() {
            if track.requester.is_some() && !track.attachment {
                state.station = Some(track.clone());
            }
            match media::stream(&track) {
                Ok(source) => return self.play(state, track, source, false).await,
                Err(_) => tracing::warn!("could not open queued media process"),
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
struct TrackFinished {
    voice: Arc<Voice>,
    generation: u64,
    failed: bool,
}

#[async_trait]
impl EventHandler for TrackFinished {
    async fn act(&self, _context: &EventContext<'_>) -> Option<Event> {
        let event = self.clone();
        tokio::spawn(async move {
            if event.finish().await.is_err() {
                tracing::warn!("could not advance voice queue");
            }
        });
        None
    }
}

impl TrackFinished {
    async fn finish(self) -> Result<()> {
        let Some(player) = self.voice.player.upgrade() else {
            return Ok(());
        };
        let mut state = player.lock().await;
        let Some(current) = &state.current else {
            return Ok(());
        };
        if current.generation != self.generation {
            return Ok(());
        }
        let current = state.current.take().context("Track already cleared.")?;
        if self.failed && !current.buffered && !current.track.attachment {
            drop(state);
            let buffered = media::buffer(&current.track).await;
            state = player.lock().await;
            if state.generation != self.generation || state.current.is_some() {
                return Ok(());
            }
            if let Ok(input) = buffered {
                return self
                    .voice
                    .play(&mut state, current.track, input, true)
                    .await;
            }
        }
        if !self.failed {
            self.voice
                .store
                .played(self.voice.guild.get(), current.track.clone())
                .await?;
        }
        if state.repeating && !self.failed {
            state.upcoming.push_front(current.track);
        }
        if state.autodj && state.upcoming.is_empty() && !self.failed {
            if let Some(seed) = state.station.clone() {
                let query = format!("{} songs", seed.uploader);
                drop(state);
                let next = tokio::time::timeout(
                    Duration::from_secs(35),
                    media::resolve(&query, &self.voice.http),
                )
                .await;
                state = player.lock().await;
                if state.generation != self.generation || state.current.is_some() {
                    return Ok(());
                }
                if state.autodj && state.upcoming.is_empty() {
                    if let Some(track) = next
                        .ok()
                        .and_then(Result::ok)
                        .and_then(|tracks| tracks.into_iter().next())
                    {
                        if track.url != seed.url && !state.related.contains(&track.url) {
                            state.related.push_back(track.url.clone());
                            if state.related.len() > 20 {
                                state.related.pop_front();
                            }
                            state.upcoming.push_back(track);
                        }
                    }
                }
            }
        }
        self.voice.advance(&mut state).await
    }
}

pub async fn enqueue(
    discord: &DiscordContext,
    data: &Data,
    guild: GuildId,
    channel: ChannelId,
    tracks: Vec<Track>,
) -> Result<usize> {
    if tracks.is_empty() {
        bail!("There are no tracks to queue.");
    }
    let player = state(data, guild).await;
    let mut state = player.lock().await;
    if tracks.len() + state.upcoming.len() > MAX_QUEUE {
        bail!("The queue can hold up to {MAX_QUEUE} upcoming tracks.");
    }
    let manager = songbird::get(discord)
        .await
        .context("Voice is unavailable.")?;
    let existing = if let Some(call) = manager.get(guild) {
        call.lock().await.current_channel()
    } else {
        None
    };
    match existing {
        Some(active) if active != channel.into() => {
            bail!("Join my current voice channel to queue music.")
        }
        Some(_) => {}
        None => {
            tokio::time::timeout(Duration::from_secs(15), manager.join(guild, channel))
                .await
                .context("Voice connection timed out.")?
                .context("Could not connect. Check Connect and Speak permissions.")?;
        }
    }
    state.autodj = data.store.autodj(guild.get()).await?;
    let count = tracks.len();
    for track in tracks {
        if let Err(error) = data.store.request(guild.get(), track.clone()).await {
            let _ = error;
            tracing::warn!("request statistics write failed");
        }
        state.upcoming.push_back(track);
    }
    if state.current.is_none() {
        let voice = Arc::new(Voice::new(discord, data, guild, channel, &player));
        voice.advance(&mut state).await?;
        if state.current.is_none() {
            bail!("Could not start playback.");
        }
    }
    Ok(count)
}
