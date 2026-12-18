use crate::{media::Track, player, store::display, voice_channel, BotContext, Data, NAME};
use anyhow::{bail, Context as _, Result};
use serenity::all::*;
use std::{sync::Arc, time::Duration};
use tokio::sync::Mutex;

const PREFIX: &str = "music:";
const ACTIONS: &[(&str, &str)] = &[
    ("favorites", "My favourites"),
    ("save", "Save current track"),
    ("play_fav", "Play a favourite"),
    ("remove_fav", "Remove a favourite"),
    ("playlists", "My playlists"),
    ("create", "Create playlist"),
    ("add", "Add current track to playlist"),
    ("show", "View playlist"),
    ("play_list", "Play playlist"),
    ("remove", "Remove track from playlist"),
    ("delete", "Delete playlist"),
    ("history", "Recent tracks"),
    ("mine", "My recent requests"),
    ("stats", "My stats"),
    ("leaderboard", "Server leaderboard"),
];

pub async fn private(ctx: BotContext<'_>, content: &str) -> Result<()> {
    ctx.send(
        poise::CreateReply::default()
            .ephemeral(true)
            .content(content),
    )
    .await?;
    Ok(())
}

pub fn safe_error(error: &anyhow::Error) -> &str {
    let allowed = [
        "Join my current voice channel to queue music.",
        "Voice connection timed out.",
        "Could not connect. Check Connect and Speak permissions.",
        "The queue can hold up to 50 upcoming tracks.",
        "There are no tracks to queue.",
        "That playlist does not exist.",
        "That playlist already has 100 tracks.",
        "Temporary uploads cannot be saved.",
        "Nothing is playing.",
        "Join a voice channel first.",
        "Join my voice channel to pause or resume.",
        "Volume must be between 0 and 100.",
        "Enter a track number between 1 and 100.",
        "No favourite matches that title.",
        "Enter a title or playlist name.",
        "Manage Server permission required.",
    ];
    allowed
        .into_iter()
        .find(|msg| error.to_string() == *msg)
        .unwrap_or("Could not complete the request. Try again shortly.")
}

pub fn buttons() -> Vec<CreateActionRow> {
    [
        [
            ("toggle", "Pause / Resume"),
            ("skip", "Skip"),
            ("stop", "Stop"),
            ("queue", "Queue"),
            ("save", "Save"),
        ],
        [
            ("shuffle", "Shuffle"),
            ("repeat", "Repeat"),
            ("autodj", "Auto-DJ"),
            ("volume", "Volume"),
            ("refresh", "Refresh"),
        ],
    ]
    .into_iter()
    .map(|row| {
        CreateActionRow::Buttons(
            row.into_iter()
                .map(|(id, label)| {
                    CreateButton::new(format!("{PREFIX}{id}"))
                        .label(label)
                        .style(ButtonStyle::Secondary)
                })
                .collect(),
        )
    })
    .collect()
}

pub fn library_menu() -> Vec<CreateActionRow> {
    let options = ACTIONS
        .iter()
        .map(|(id, label)| CreateSelectMenuOption::new(*label, *id))
        .collect();
    vec![CreateActionRow::SelectMenu(
        CreateSelectMenu::new(
            format!("{PREFIX}library"),
            CreateSelectMenuKind::String { options },
        )
        .placeholder("Choose a library action"),
    )]
}

fn track_text(track: &Track) -> String {
    let name = track
        .requester
        .as_ref()
        .map(|(_, name)| display(name, 42))
        .unwrap_or_else(|| "Auto-DJ".into());
    format!(
        "{} · {}:{:02} · {}",
        display(&track.title, 80),
        track.duration / 60,
        track.duration % 60,
        name
    )
}

pub async fn player_embed(data: &Data, guild: GuildId) -> CreateEmbed {
    let state = player::state(data, guild).await;
    render_player(&state).await
}

async fn render_player(state: &Mutex<player::Player>) -> CreateEmbed {
    let (current, upcoming) = {
        let state = state.lock().await;
        let current = state.current.as_ref().map(|playing| {
            (
                playing.track.clone(),
                playing.handle.clone(),
                playing.paused,
            )
        });
        let upcoming = state
            .upcoming
            .iter()
            .take(5)
            .map(track_text)
            .collect::<Vec<_>>();
        (current, upcoming)
    };
    let mut embed = CreateEmbed::new()
        .colour(0xff1493)
        .title(NAME)
        .timestamp(Timestamp::now());
    if let Some((track, handle, paused)) = current {
        let elapsed =
            tokio::time::timeout(std::time::Duration::from_millis(300), handle.get_info())
                .await
                .ok()
                .and_then(Result::ok)
                .map_or(0, |info| info.position.as_secs());
        embed = embed.description(track_text(&track)).field(
            if paused { "Paused" } else { "Position" },
            format!("{}:{:02}", elapsed / 60, elapsed % 60),
            true,
        );
    } else {
        embed = embed.description("Nothing is playing.");
    }
    if !upcoming.is_empty() {
        embed = embed.field("Up next", upcoming.join("\n"), false);
    }
    embed.footer(CreateEmbedFooter::new("ECHO DECK • Music"))
}

pub async fn publish_player(
    ctx: &Context,
    data: &Data,
    guild: GuildId,
    channel: ChannelId,
) -> Result<()> {
    let state = player::state(data, guild).await;
    {
        let mut locked = state.lock().await;
        if locked.panel_active {
            return Ok(());
        }
        locked.panel_active = true;
    }
    let created = channel
        .send_message(
            &ctx.http,
            CreateMessage::new()
                .embed(render_player(&state).await)
                .components(buttons())
                .allowed_mentions(CreateAllowedMentions::new()),
        )
        .await;
    let message = match created {
        Ok(message) => message.id,
        Err(error) => {
            state.lock().await.panel_active = false;
            return Err(error.into());
        }
    };
    let target = Arc::downgrade(&state);
    let http = ctx.http.clone();
    tokio::spawn(async move {
        let mut idle = 0;
        loop {
            tokio::time::sleep(Duration::from_secs(12)).await;
            let Some(state) = target.upgrade() else {
                let _ = channel
                    .edit_message(
                        &http,
                        message,
                        EditMessage::new()
                            .embed(
                                CreateEmbed::new()
                                    .title(NAME)
                                    .description("Voice disconnected."),
                            )
                            .components(Vec::new()),
                    )
                    .await;
                break;
            };
            let empty = {
                let state = state.lock().await;
                state.current.is_none() && state.upcoming.is_empty()
            };
            idle = if empty { idle + 1 } else { 0 };
            let ended = idle >= 6;
            let components = if ended { Vec::new() } else { buttons() };
            let success = channel
                .edit_message(
                    &http,
                    message,
                    EditMessage::new()
                        .embed(render_player(&state).await)
                        .components(components)
                        .allowed_mentions(CreateAllowedMentions::new()),
                )
                .await
                .is_ok();
            if ended || !success {
                state.lock().await.panel_active = false;
                break;
            }
        }
    });
    Ok(())
}

fn rows(values: Vec<String>) -> String {
    if values.is_empty() {
        return "Nothing to show yet.".into();
    }
    let mut text = String::new();
    for (index, line) in values.iter().take(10).enumerate() {
        let line = format!("{}. {line}\n", index + 1);
        if text.encode_utf16().count() + line.encode_utf16().count() > 1700 {
            break;
        }
        text.push_str(&line);
    }
    text
}

fn may_manage(member: Option<&Member>) -> bool {
    manager_permission(member.and_then(|member| member.permissions))
}

fn manager_permission(permissions: Option<Permissions>) -> bool {
    permissions
        .is_some_and(|p| p.intersects(Permissions::ADMINISTRATOR | Permissions::MANAGE_GUILD))
}

struct Action<'a> {
    ctx: &'a Context,
    data: &'a Data,
    guild: GuildId,
    user: &'a User,
    manager: bool,
    text_channel: ChannelId,
}

impl Action<'_> {
    fn require_manager(&self) -> Result<()> {
        if !self.manager {
            bail!("Manage Server permission required.");
        }
        Ok(())
    }

    async fn active(&self) -> Result<Track> {
        player::state(self.data, self.guild)
            .await
            .lock()
            .await
            .current
            .as_ref()
            .map(|playing| playing.track.clone())
            .context("Nothing is playing.")
    }

    async fn queue_tracks(&self, mut tracks: Vec<Track>) -> Result<String> {
        for track in &mut tracks {
            track.requester = Some((self.user.id.get(), self.user.display_name().into()));
        }
        let channel = voice_channel(self.ctx, self.guild, self.user.id)
            .context("Join a voice channel first.")?;
        let count = player::enqueue(self.ctx, self.data, self.guild, channel, tracks).await?;
        if publish_player(self.ctx, self.data, self.guild, self.text_channel)
            .await
            .is_err()
        {
            tracing::warn!("could not publish the voice controller");
        }
        Ok(format!("Queued {count} track(s)."))
    }

    async fn run(&self, id: &str, value: &str, extra: &str) -> Result<String> {
        let (guild, user) = (self.guild.get(), self.user.id.get());
        let db = &self.data.store;
        let text = |yes: bool, success: &str, empty: &str| {
            if yes {
                success.to_owned()
            } else {
                empty.to_owned()
            }
        };
        let name = || -> Result<String> {
            let value = value.trim();
            if value.is_empty() {
                bail!("Enter a title or playlist name.");
            }
            Ok(value.chars().take(50).collect())
        };
        match id {
            "save" => Ok(text(
                db.save(
                    guild,
                    user,
                    self.user.display_name().into(),
                    self.active().await?,
                )
                .await?,
                "Saved to favourites.",
                "This track is already saved.",
            )),
            "favorites" => Ok(rows(
                db.favorites(guild, user)
                    .await?
                    .iter()
                    .map(|track| display(&track.title, 100))
                    .collect(),
            )),
            "play_fav" | "remove_fav" => {
                let value = value.trim().to_lowercase();
                if value.is_empty() {
                    bail!("Enter a title or playlist name.");
                }
                let favorites = db.favorites(guild, user).await?;
                let track = favorites
                    .iter()
                    .find(|track| track.title.to_lowercase() == value)
                    .or_else(|| {
                        favorites
                            .iter()
                            .find(|track| track.title.to_lowercase().contains(&value))
                    })
                    .cloned()
                    .context("No favourite matches that title.")?;
                if id == "play_fav" {
                    self.queue_tracks(vec![track]).await
                } else {
                    Ok(text(
                        db.remove_favorite(guild, user, track.url).await?,
                        "Removed from favourites.",
                        "That track is already absent.",
                    ))
                }
            }
            "playlists" => Ok(rows(db.playlists(guild, user).await?)),
            "create" => Ok(text(
                db.create_playlist(guild, user, name()?).await?,
                "Playlist created.",
                "That playlist already exists.",
            )),
            "add" => Ok(text(
                db.add_playlist_track(guild, user, name()?, self.active().await?)
                    .await?,
                "Track added.",
                "That track is already in the playlist.",
            )),
            "show" => Ok(rows(
                db.playlist(guild, user, name()?)
                    .await?
                    .iter()
                    .map(|track| display(&track.title, 120))
                    .collect(),
            )),
            "play_list" => {
                self.queue_tracks(db.playlist(guild, user, name()?).await?)
                    .await
            }
            "remove" => {
                let position = extra
                    .trim()
                    .parse::<u64>()
                    .ok()
                    .filter(|n| (1..=100).contains(n))
                    .context("Enter a track number between 1 and 100.")?;
                Ok(text(
                    db.remove_playlist_track(guild, user, name()?, position)
                        .await?,
                    "Track removed.",
                    "There is no track at that position.",
                ))
            }
            "delete" => {
                db.delete_playlist(guild, user, name()?).await?;
                Ok("Playlist deleted.".into())
            }
            "history" | "mine" => Ok(rows(
                db.history(guild, (id == "mine").then_some(user)).await?,
            )),
            "stats" | "leaderboard" => Ok(rows(
                db.stats(guild, (id == "stats").then_some(user)).await?,
            )),
            _ => self.control(id, value).await,
        }
    }

    async fn control(&self, id: &str, value: &str) -> Result<String> {
        let player = player::state(self.data, self.guild).await;
        let mut state = player.lock().await;
        if id == "queue" {
            let mut lines: Vec<_> = state.upcoming.iter().map(track_text).collect();
            if let Some(current) = &state.current {
                lines.insert(0, format!("Now playing · {}", track_text(&current.track)));
            }
            return Ok(rows(lines));
        }
        if id != "toggle" {
            self.require_manager()?;
        }
        match id {
            "toggle" => {
                let manager = songbird::get(self.ctx)
                    .await
                    .context("Voice is unavailable.")?;
                let call = manager.get(self.guild).context("Nothing is playing.")?;
                let active = call.lock().await.current_channel();
                let requester = voice_channel(self.ctx, self.guild, self.user.id)
                    .map(songbird::id::ChannelId::from);
                if active.is_none() || requester != active {
                    bail!("Join my voice channel to pause or resume.");
                }
                let playing = state.current.as_mut().context("Nothing is playing.")?;
                if playing.paused {
                    playing.handle.play()?;
                } else {
                    playing.handle.pause()?;
                }
                playing.paused = !playing.paused;
                Ok(if playing.paused {
                    "Paused."
                } else {
                    "Resumed."
                }
                .into())
            }
            "skip" => {
                state.repeating = false;
                state
                    .current
                    .as_ref()
                    .context("Nothing is playing.")?
                    .handle
                    .stop()?;
                Ok("Skipped. Repeat is off.".into())
            }
            "stop" => {
                state.clear();
                if let Some(manager) = songbird::get(self.ctx).await {
                    if manager.get(self.guild).is_some() {
                        manager.remove(self.guild).await?;
                    }
                }
                Ok("Queue cleared. Voice disconnected.".into())
            }
            "shuffle" => {
                state.shuffle();
                Ok("Upcoming tracks shuffled.".into())
            }
            "repeat" => {
                state.repeating = !state.repeating;
                Ok(if state.repeating {
                    "Repeat on."
                } else {
                    "Repeat off."
                }
                .into())
            }
            "autodj" => {
                let enabled = !self.data.store.autodj(self.guild.get()).await?;
                self.data
                    .store
                    .set_autodj(self.guild.get(), self.user.id.get(), enabled)
                    .await?;
                state.autodj = enabled;
                Ok(if enabled {
                    "Auto-DJ on."
                } else {
                    "Auto-DJ off."
                }
                .into())
            }
            "volume" => {
                let volume = value
                    .trim()
                    .parse::<u8>()
                    .ok()
                    .filter(|v| *v <= 100)
                    .context("Volume must be between 0 and 100.")?;
                state.volume = volume;
                if let Some(current) = &state.current {
                    current.handle.set_volume(f32::from(volume) / 100.0)?;
                }
                Ok(format!("Player volume set to {volume}%."))
            }
            _ => bail!("Unknown player action."),
        }
    }
}

fn needs_modal(id: &str) -> bool {
    matches!(
        id,
        "play_fav"
            | "remove_fav"
            | "create"
            | "add"
            | "show"
            | "play_list"
            | "remove"
            | "delete"
            | "volume"
    )
}

fn modal(id: &str) -> CreateModal {
    let (label, length) = match id {
        "volume" => ("Volume from 0 to 100", 3),
        "play_fav" | "remove_fav" => ("Track title", 200),
        _ => ("Playlist name", 50),
    };
    let mut fields = vec![CreateActionRow::InputText(
        CreateInputText::new(InputTextStyle::Short, label, "value").max_length(length),
    )];
    if id == "remove" {
        fields.push(CreateActionRow::InputText(
            CreateInputText::new(InputTextStyle::Short, "Track position", "extra").max_length(3),
        ));
    }
    let title = ACTIONS
        .iter()
        .find(|(key, _)| *key == id)
        .map_or("Set player volume", |(_, label)| *label);
    CreateModal::new(format!("{PREFIX}modal:{id}"), title).components(fields)
}

pub async fn event(ctx: &Context, event: &FullEvent, data: &Data) {
    let result = match event {
        FullEvent::InteractionCreate {
            interaction: Interaction::Component(i),
        } => component(ctx, data, i).await,
        FullEvent::InteractionCreate {
            interaction: Interaction::Modal(i),
        } => submitted(ctx, data, i).await,
        FullEvent::VoiceStateUpdate { new, .. }
            if new.user_id == ctx.cache.current_user().id && new.channel_id.is_none() =>
        {
            if let Some(guild) = new.guild_id {
                if let Some(player) = data.players.lock().await.remove(&guild) {
                    player.lock().await.clear();
                }
            }
            Ok(())
        }
        _ => Ok(()),
    };
    if result.is_err() {
        tracing::warn!("component action failed");
    }
}

async fn component(ctx: &Context, data: &Data, i: &ComponentInteraction) -> Result<()> {
    let Some(mut id) = i.data.custom_id.strip_prefix(PREFIX) else {
        return Ok(());
    };
    let Some(guild) = i.guild_id else {
        return Ok(());
    };
    if id == "library" {
        let ComponentInteractionDataKind::StringSelect { values } = &i.data.kind else {
            return Ok(());
        };
        let Some(value) = values.first() else {
            return Ok(());
        };
        if !ACTIONS.iter().any(|(key, _)| *key == value) {
            return Ok(());
        }
        id = value;
    }
    let action = Action {
        ctx,
        data,
        guild,
        user: &i.user,
        manager: may_manage(i.member.as_ref()),
        text_channel: i.channel_id,
    };
    if needs_modal(id) && (id != "volume" || action.manager) {
        i.create_response(&ctx.http, CreateInteractionResponse::Modal(modal(id)))
            .await?;
        return Ok(());
    }
    i.create_response(
        &ctx.http,
        CreateInteractionResponse::Defer(CreateInteractionResponseMessage::new().ephemeral(true)),
    )
    .await?;
    let update = if id == "refresh" {
        EditInteractionResponse::new()
            .embed(player_embed(data, guild).await)
            .components(buttons())
    } else {
        let result = action.run(id, "", "").await;
        EditInteractionResponse::new()
            .content(result.unwrap_or_else(|err| safe_error(&err).to_owned()))
            .allowed_mentions(CreateAllowedMentions::new())
    };
    i.edit_response(&ctx.http, update).await?;
    Ok(())
}

async fn submitted(ctx: &Context, data: &Data, i: &ModalInteraction) -> Result<()> {
    let Some(id) = i.data.custom_id.strip_prefix("music:modal:") else {
        return Ok(());
    };
    let Some(guild) = i.guild_id else {
        return Ok(());
    };
    if !needs_modal(id) {
        return Ok(());
    }
    i.create_response(
        &ctx.http,
        CreateInteractionResponse::Defer(CreateInteractionResponseMessage::new().ephemeral(true)),
    )
    .await?;
    let mut value = "";
    let mut extra = "";
    for component in i.data.components.iter().flat_map(|row| &row.components) {
        if let ActionRowComponent::InputText(input) = component {
            match input.custom_id.as_str() {
                "value" => value = input.value.as_deref().unwrap_or_default(),
                "extra" => extra = input.value.as_deref().unwrap_or_default(),
                _ => {}
            }
        }
    }
    let action = Action {
        ctx,
        data,
        guild,
        user: &i.user,
        manager: may_manage(i.member.as_ref()),
        text_channel: i.channel_id,
    };
    let result = action.run(id, value, extra).await;
    i.edit_response(
        &ctx.http,
        EditInteractionResponse::new()
            .content(result.unwrap_or_else(|err| safe_error(&err).to_owned()))
            .allowed_mentions(CreateAllowedMentions::new()),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_members_do_not_get_manager_controls() {
        assert!(!manager_permission(None));
        assert!(!manager_permission(Some(
            Permissions::SPEAK | Permissions::CONNECT
        )));
        assert!(manager_permission(Some(Permissions::MANAGE_GUILD)));
        assert!(manager_permission(Some(Permissions::ADMINISTRATOR)));
    }
}
