mod media;
mod player;
mod providers;
mod store;
mod ui;

use anyhow::{anyhow, Context, Result};
use serenity::all::*;
use songbird::SerenityInit;
use std::{collections::HashMap, env, path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::{Mutex, Semaphore};

type BotContext<'a> = poise::Context<'a, Data, anyhow::Error>;

pub struct Data {
    players: Mutex<HashMap<GuildId, Arc<Mutex<player::Player>>>>,
    store: store::Store,
    http: reqwest::Client,
    extractors: Semaphore,
}

pub const NAME: &str = "Echo Deck";

fn database() -> PathBuf {
    env::var_os("ECHO_DECK_STATS_DB")
        .map(PathBuf::from)
        .unwrap_or_else(|| "data/media_stats.db".into())
}

fn voice_channel(ctx: &serenity::all::Context, guild: GuildId, user: UserId) -> Option<ChannelId> {
    ctx.cache.guild(guild)?.voice_states.get(&user)?.channel_id
}

#[poise::command(slash_command, guild_only)]
async fn play(
    ctx: BotContext<'_>,
    #[description = "Song name or music URL"] query: Option<String>,
    #[description = "Optional Discord audio upload"] attachment: Option<Attachment>,
) -> Result<()> {
    let guild = ctx.guild_id().context("Use /play in a server.")?;
    let user = ctx.author();
    let Some(channel) = voice_channel(ctx.serenity_context(), guild, user.id) else {
        return ui::private(ctx, "Join a voice channel first.").await;
    };
    if query.is_some() == attachment.is_some() {
        return ui::private(ctx, "Give me one song name, link or audio upload.").await;
    }
    ctx.defer_ephemeral().await?;
    let Some(_permit) = ctx.data().extractors.try_acquire().ok() else {
        return ui::private(ctx, "The music search is busy. Try again shortly.").await;
    };
    let result = if let Some(upload) = attachment {
        media::attachment(&upload.url, &upload.filename, upload.size).map(|track| vec![track])
    } else {
        media::resolve(query.as_deref().unwrap_or_default(), &ctx.data().http).await
    };
    let Ok(mut tracks) = result else {
        return ui::private(
            ctx,
            "Could not load that source. Try another supported link, search or audio upload.",
        )
        .await;
    };
    if voice_channel(ctx.serenity_context(), guild, user.id) != Some(channel) {
        return ui::private(
            ctx,
            "Your voice channel changed while the request was loading.",
        )
        .await;
    }
    for track in &mut tracks {
        track.requester = Some((user.id.get(), user.display_name().to_owned()));
    }
    let result = player::enqueue(ctx.serenity_context(), ctx.data(), guild, channel, tracks).await;
    match result {
        Ok(_) => {
            if ui::publish_player(ctx.serenity_context(), ctx.data(), guild, ctx.channel_id())
                .await
                .is_err()
            {
                tracing::warn!("could not publish the voice controller");
                ctx.send(
                    poise::CreateReply::default()
                        .ephemeral(true)
                        .embed(ui::player_embed(ctx.data(), guild).await)
                        .components(ui::buttons()),
                )
                .await?;
                return Ok(());
            }
            ui::private(ctx, "Request queued.").await
        }
        Err(error) => ui::private(ctx, ui::safe_error(&error)).await,
    }
}

#[poise::command(slash_command, guild_only)]
async fn player(ctx: BotContext<'_>) -> Result<()> {
    let guild = ctx.guild_id().context("Use /player in a server.")?;
    ctx.send(
        poise::CreateReply::default()
            .ephemeral(true)
            .embed(ui::player_embed(ctx.data(), guild).await)
            .components(ui::buttons()),
    )
    .await?;
    Ok(())
}

#[poise::command(slash_command, guild_only)]
async fn library(ctx: BotContext<'_>) -> Result<()> {
    ctx.send(
        poise::CreateReply::default()
            .ephemeral(true)
            .content("Your library for this server")
            .components(ui::library_menu()),
    )
    .await?;
    Ok(())
}

#[poise::command(slash_command, guild_only)]
async fn help(ctx: BotContext<'_>) -> Result<()> {
    ui::private(ctx, "/play queues a song, link or audio upload. /player opens playback controls and the queue. /library opens favourites, playlists, recent requests and stats. Join the active voice channel to queue music or pause and resume. Manage Server controls skip, stop, shuffle, repeat, volume and Auto-DJ.").await
}

fn registration() -> Result<Option<GuildId>> {
    match env::var("DISCORD_TEST_GUILD_ID") {
        Ok(id) if !id.is_empty() => Ok(Some(GuildId::new(id.parse::<u64>().ok().filter(|id| *id != 0).context("Invalid DISCORD_TEST_GUILD_ID.")?))),
        _ if env::var("DISCORD_SYNC_GLOBAL").as_deref() == Ok("1") => Ok(None),
        _ => Err(anyhow!("Set DISCORD_TEST_GUILD_ID for an isolated app, or DISCORD_SYNC_GLOBAL=1 to register global commands.")),
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    if let Ok(mut terminate) =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = terminate.recv() => {} }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::from_default_env().add_directive("info".parse()?),
        )
        .init();
    if env::args().nth(1).as_deref() == Some("--check-db") {
        store::Store::open(database()).await?;
        println!("SQLite tables are available.");
        return Ok(());
    }
    let scope = registration()?;
    let token = env::var("DISCORD_BOT_TOKEN").context("Set DISCORD_BOT_TOKEN.")?;
    let store = store::Store::open(database()).await?;
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(14))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let opts = poise::FrameworkOptions {
        commands: vec![play(), player(), library(), help()],
        allowed_mentions: Some(CreateAllowedMentions::new()),
        event_handler: |framework, event| {
            Box::pin(async move {
                ui::event(framework.serenity_context, event, framework.user_data).await;
                Ok(())
            })
        },
        on_error: |error| {
            Box::pin(async move {
                if let poise::FrameworkError::Command { ctx, .. } = error {
                    tracing::warn!("Discord command failed");
                    let _ = ui::private(ctx, "The command failed. Try again shortly.").await;
                } else {
                    tracing::warn!("Discord framework event failed");
                }
            })
        },
        ..Default::default()
    };
    let framework = poise::Framework::builder()
        .options(opts)
        .setup(move |ctx, ready, framework| {
            Box::pin(async move {
                tracing::info!(guilds = ready.guilds.len(), "gateway ready");
                match scope {
                    Some(id) => {
                        poise::builtins::register_in_guild(ctx, &framework.options().commands, id)
                            .await?
                    }
                    None => {
                        poise::builtins::register_globally(ctx, &framework.options().commands)
                            .await?
                    }
                }
                Ok(Data {
                    players: Mutex::default(),
                    store,
                    http,
                    extractors: Semaphore::new(3),
                })
            })
        })
        .build();
    let mut client = ClientBuilder::new(
        token,
        GatewayIntents::GUILDS | GatewayIntents::GUILD_VOICE_STATES,
    )
    .register_songbird()
    .framework(framework)
    .await?;
    let shards = client.shard_manager.clone();
    let voice = client
        .data
        .read()
        .await
        .get::<songbird::SongbirdKey>()
        .cloned();
    tokio::select! {
        result = client.start() => result.context("Discord connection stopped.")?,
        _ = shutdown_signal() => {
            if let Some(voice) = voice {
                let guilds = voice.iter().map(|(guild, _)| guild).collect::<Vec<_>>();
                let _ = tokio::time::timeout(Duration::from_secs(8), async {
                    for guild in guilds { let _ = voice.remove(guild).await; }
                }).await;
            }
            shards.shutdown_all().await;
        },
    }
    Ok(())
}
