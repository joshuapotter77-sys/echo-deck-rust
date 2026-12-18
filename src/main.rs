use anyhow::{Context, Result};
use poise::serenity_prelude as discord;
use serenity::{all::GatewayIntents, async_trait};
use songbird::{
    input::Input, Event, EventContext, EventHandler as VoiceEventHandler, SerenityInit,
};
use std::{collections::HashMap, env, sync::Arc, time::Duration};
use tokio::{process::Command, sync::Mutex};

type ContextMenu = poise::Context<'static, Data, anyhow::Error>;

#[derive(Clone)]
struct Track {
    title: String,
    webpage: String,
    requester: String,
    duration: u64,
}
#[derive(Default)]
struct GuildPlayer {
    queue: Vec<Track>,
    current: Option<Track>,
}
struct Data {
    players: Mutex<HashMap<u64, GuildPlayer>>,
}

#[poise::command(slash_command, guild_only)]
async fn play(
    ctx: ContextMenu<'_>,
    #[description = "Song name or supported music URL"] query: String,
) -> Result<()> {
    ctx.defer().await?;
    let guild = ctx.guild_id().context("Use this command in a server")?;
    let channel = ctx
        .guild()
        .and_then(|g| {
            g.voice_states
                .get(&ctx.author().id)
                .and_then(|v| v.channel_id)
        })
        .context("Join a voice channel first")?;
    let manager = songbird::get(ctx.serenity_context())
        .await
        .context("Voice manager unavailable")?
        .clone();
    if let Some(call) = manager.get(guild) {
        let call = call.lock().await;
        if call.current_channel().await != Some(channel.into()) {
            anyhow::bail!("Join my current voice channel to queue music")
        }
    } else {
        manager
            .join(guild, channel)
            .await
            .context("Could not join voice")?;
    }
    let track = resolve(&query).await?;
    let mut players = ctx.data().players.lock().await;
    let player = players.entry(guild.get()).or_default();
    if player.current.is_none() {
        player.current = Some(track.clone());
        drop(players);
        enqueue(ctx, guild, channel, track).await?;
        ctx.say("Playing your request.").await?;
    } else {
        player.queue.push(track);
        let pos = player.queue.len();
        drop(players);
        ctx.say(format!("Added to the queue at position {pos}."))
            .await?;
    }
    Ok(())
}

async fn resolve(query: &str) -> Result<Track> {
    let bin = env::var("YTDLP_PATH").unwrap_or_else(|_| "yt-dlp".into());
    let search = if url::Url::parse(query).is_ok() {
        query.to_owned()
    } else {
        format!("ytsearch8:{query}")
    };
    let out = Command::new(bin)
        .args([
            "--dump-single-json",
            "--no-warnings",
            "--no-playlist",
            "--socket-timeout",
            "15",
            &search,
        ])
        .kill_on_drop(true)
        .output()
        .await
        .context("Could not start yt-dlp")?;
    if !out.status.success() {
        anyhow::bail!("Could not find or access that music source")
    }
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    let entries = doc.get("entries").and_then(|v| v.as_array());
    let item = entries.and_then(|v| v.first()).unwrap_or(&doc);
    Ok(Track {
        title: item["title"].as_str().unwrap_or("Unknown Track").to_owned(),
        webpage: item["webpage_url"].as_str().unwrap_or(query).to_owned(),
        requester: "member".into(),
        duration: item["duration"].as_u64().unwrap_or_default(),
    })
}

async fn enqueue(
    ctx: &serenity::Context,
    guild: serenity::all::GuildId,
    channel: serenity::all::ChannelId,
    track: Track,
) -> Result<()> {
    let manager = songbird::get(ctx)
        .await
        .context("Voice manager unavailable")?;
    let call = manager.get(guild).context("Voice call ended")?;
    let mut call = call.lock().await;
    if call.current_channel().await != Some(channel.into()) {
        anyhow::bail!("Voice channel changed before playback")
    }
    let ytdlp = env::var("YTDLP_PATH").unwrap_or_else(|_| "yt-dlp".into());
    let ffmpeg = env::var("FFMPEG_PATH").unwrap_or_else(|_| "ffmpeg".into());
    let child = Command::new(ytdlp)
        .args([
            "--no-warnings",
            "-f",
            "bestaudio/best",
            "-o",
            "-",
            "--socket-timeout",
            "15",
            &track.webpage,
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let stdout = child.stdout.context("yt-dlp has no audio pipe")?;
    let input = Input::from(songbird::input::ChildContainer::from(child, stdout));
    call.enqueue_input(input).await;
    let _ = ffmpeg;
    call.add_global_event(
        Event::Track(songbird::TrackEvent::End),
        TrackDone {
            guild: guild.get(),
            data: ctx.data().clone(),
        },
    );
    tracing::info!(title=%track.title,duration=track.duration,"track queued");
    Ok(())
}
#[derive(Clone)]
struct TrackDone {
    guild: u64,
    data: Arc<Data>,
}
#[async_trait]
impl VoiceEventHandler for TrackDone {
    async fn act(&self, _: &EventContext<'_>) -> Option<Event> {
        let mut p = self.data.players.lock().await;
        if let Some(g) = p.get_mut(&self.guild) {
            g.current = None;
        }
        None
    }
}

#[poise::command(slash_command, guild_only)]
async fn queue(ctx: ContextMenu<'_>) -> Result<()> {
    let id = ctx.guild_id().unwrap().get();
    let p = ctx.data().players.lock().await;
    let g = p.get(&id);
    let rows = g
        .map(|g| {
            g.queue
                .iter()
                .take(10)
                .enumerate()
                .map(|(i, t)| format!("{}. **{}** · {}", i + 1, t.title, t.requester))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "The queue is empty.".into());
    ctx.say(rows).await?;
    Ok(())
}
#[poise::command(slash_command, guild_only)]
async fn nowplaying(ctx: ContextMenu<'_>) -> Result<()> {
    let id = ctx.guild_id().unwrap().get();
    let p = ctx.data().players.lock().await;
    let text = p
        .get(&id)
        .and_then(|g| g.current.as_ref())
        .map(|t| format!("**{}** · requested by {}", t.title, t.requester))
        .unwrap_or_else(|| "Nothing is playing.".into());
    ctx.say(text).await?;
    Ok(())
}
#[poise::command(slash_command)]
async fn help(ctx: ContextMenu<'_>) -> Result<()> {
    ctx.say("Echo Deck Rust preview. `/play`, `/queue`, `/nowplaying`, `/help`. Python remains the complete version.").await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt().with_env_filter("info").init();
    let token = env::var("DISCORD_BOT_TOKEN").context("Set DISCORD_BOT_TOKEN")?;
    let intents = GatewayIntents::GUILDS | GatewayIntents::GUILD_VOICE_STATES;
    let framework = poise::Framework::builder()
        .options(poise::FrameworkOptions {
            commands: vec![play(), queue(), nowplaying(), help()],
            ..Default::default()
        })
        .setup(|ctx, ready, _| {
            Box::pin(async move {
                tracing::info!(user=%ready.user.name,"gateway ready");
                let manager = songbird::get(ctx).await.unwrap();
                manager.remove_all_global_events();
                Ok(Data {
                    players: Mutex::new(HashMap::new()),
                })
            })
        })
        .build();
    let mut client = discord::ClientBuilder::new(token, intents)
        .register_songbird()
        .framework(framework)
        .await?;
    tokio::select! {r=client.start()=>r?,_=tokio::signal::ctrl_c()=>{client.shard_manager.shutdown_all().await;}}
    Ok(())
}
