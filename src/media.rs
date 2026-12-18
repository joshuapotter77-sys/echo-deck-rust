use anyhow::{bail, Context, Result};
use serde::Deserialize;
use songbird::input::{ChildContainer, Input};
use std::{collections::HashSet, env, process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command};
use url::Url;

#[derive(Clone, Debug)]
pub struct Track {
    pub title: String,
    pub url: String,
    pub uploader: String,
    pub duration: u64,
    pub requester: Option<(u64, String)>,
    pub attachment: bool,
}

#[derive(Deserialize)]
struct Metadata {
    title: Option<String>,
    webpage_url: Option<String>,
    uploader: Option<String>,
    channel: Option<String>,
    artist: Option<String>,
    duration: Option<f64>,
    entries: Option<Vec<Option<Metadata>>>,
}

fn downloader() -> String {
    env::var("YTDLP_PATH").unwrap_or_else(|_| "yt-dlp".into())
}

const EXTRACTORS: &str = "youtube.*,soundcloud.*,Bandcamp.*";

pub fn attachment(url: &str, filename: &str, size: u32) -> Result<Track> {
    let url = Url::parse(url)?;
    let extension = filename
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase());
    if !safe_https(&url)
        || !matches!(
            url.host_str(),
            Some("cdn.discordapp.com" | "media.discordapp.net")
        )
        || !url.path().starts_with("/attachments/")
        || !extension.is_some_and(|ext| {
            matches!(
                ext.as_str(),
                "mp3" | "wav" | "ogg" | "opus" | "m4a" | "flac" | "webm" | "aac"
            )
        })
        || size == 0
        || size > 20 * 1024 * 1024
    {
        bail!("Use a Discord audio attachment no larger than 20 MiB.");
    }
    Ok(Track {
        title: filename.chars().take(180).collect(),
        url: url.to_string(),
        uploader: String::new(),
        duration: 0,
        requester: None,
        attachment: true,
    })
}

fn safe_https(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
}

fn youtube_id(url: &Url) -> Option<String> {
    let id = match url.host_str()? {
        "youtu.be" | "www.youtu.be" => url.path_segments()?.next()?.to_owned(),
        "www.youtube.com" | "youtube.com" | "m.youtube.com" | "music.youtube.com" => {
            if url.path() == "/watch" {
                url.query_pairs()
                    .find(|(key, _)| key == "v")?
                    .1
                    .into_owned()
            } else {
                let mut segments = url.path_segments()?;
                if !matches!(segments.next()?, "live" | "shorts") {
                    return None;
                }
                segments.next()?.to_owned()
            }
        }
        _ => return None,
    };
    (id.len() == 11
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c)))
    .then_some(id)
}

fn playable_url(raw: &str) -> Result<String> {
    let url = Url::parse(raw).context("Invalid track URL.")?;
    if !safe_https(&url) {
        bail!("Use a supported HTTPS music link.");
    }
    if let Some(id) = youtube_id(&url) {
        return Ok(format!("https://www.youtube.com/watch?v={id}"));
    }
    let host = url.host_str().unwrap_or_default();
    if matches!(
        host,
        "soundcloud.com" | "www.soundcloud.com" | "on.soundcloud.com"
    ) || host.ends_with(".bandcamp.com")
    {
        return Ok(url.into());
    }
    bail!("Use a YouTube, SoundCloud or Bandcamp track link, or search by song and artist.");
}

fn clean(value: &str) -> String {
    value
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn score(search: &str, title: &str, uploader: &str) -> i32 {
    let query = clean(search);
    let title = clean(title);
    let uploader = clean(uploader);
    let combined = format!("{title} {uploader}");
    let words: HashSet<_> = combined.split_whitespace().collect();
    let mut score = query
        .split_whitespace()
        .filter(|word| word.chars().count() > 1 && words.contains(word))
        .count() as i32
        * 12;
    score += if query == title {
        80
    } else if !query.is_empty() && title.contains(&query) {
        45
    } else if !query.is_empty() && combined.contains(&query) {
        30
    } else {
        0
    };
    for word in [
        "cover",
        "karaoke",
        "reaction",
        "review",
        "tutorial",
        "slowed",
        "reverb",
        "sped up",
        "nightcore",
        "instrumental",
        "remix",
        "live",
        "extended",
    ] {
        if title.contains(word) && !query.contains(word) {
            score -= 35;
        }
    }
    if title.contains("official audio") || title.contains("official video") {
        score += 8;
    }
    if uploader.contains("topic") || uploader.contains("vevo") {
        score += 10;
    }
    score
}

async fn bounded_output(mut cmd: Command, max_bytes: usize, seconds: u64) -> Result<Vec<u8>> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("Could not launch the media tool.")?;
    let stdout = child.stdout.take().context("Missing media output.")?;
    let mut output = Vec::new();
    tokio::time::timeout(Duration::from_secs(seconds), async {
        stdout
            .take(max_bytes as u64 + 1)
            .read_to_end(&mut output)
            .await?;
        if output.len() > max_bytes {
            bail!("The source exceeded the media size limit.");
        }
        if !child.wait().await?.success() {
            bail!("The media provider could not serve this track.");
        }
        Ok(output)
    })
    .await
    .context("The media provider took too long.")?
}

pub async fn resolve(query: &str, http: &reqwest::Client) -> Result<Vec<Track>> {
    let query = query.trim();
    if query.is_empty() || query.chars().count() > 400 {
        bail!("Enter a song name or music link up to 400 characters.");
    }
    if query.contains("://") {
        let url = Url::parse(query)?;
        if let Some(terms) = crate::providers::search_terms(http, &url).await? {
            let mut tracks = Vec::new();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(80);
            for term in terms {
                match tokio::time::timeout_at(
                    deadline,
                    extract(&format!("ytsearch8:{term}"), &term),
                )
                .await
                {
                    Ok(Ok(track)) => tracks.push(track),
                    Ok(Err(_)) => tracing::warn!("music match failed for a collection item"),
                    Err(_) => break,
                }
            }
            if tracks.is_empty() {
                bail!("No playable tracks matched that link.");
            }
            return Ok(tracks);
        }
        let input = playable_url(query)?;
        return Ok(vec![extract(&input, query).await?]);
    }
    Ok(vec![extract(&format!("ytsearch8:{query}"), query).await?])
}

async fn extract(input: &str, search: &str) -> Result<Track> {
    let mut cmd = Command::new(downloader());
    cmd.args([
        "--ignore-config",
        "--no-warnings",
        "--no-playlist",
        "--dump-single-json",
        "--skip-download",
        "--socket-timeout",
        "10",
        "--retries",
        "1",
        "--js-runtimes",
        "node",
        "--ies",
        EXTRACTORS,
        "--",
        input,
    ]);
    let mut meta: Metadata =
        serde_json::from_slice(&bounded_output(cmd, 4 * 1024 * 1024, 35).await?)?;
    let mut candidates = meta
        .entries
        .take()
        .unwrap_or_else(|| vec![Some(meta)])
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let url = playable_url(item.webpage_url.as_deref()?).ok()?;
            let duration = item.duration.unwrap_or(0.0);
            if !(1.0..=7200.0).contains(&duration) {
                return None;
            }
            Some(Track {
                title: item.title?.chars().take(180).collect(),
                url,
                uploader: item
                    .uploader
                    .or(item.channel)
                    .or(item.artist)
                    .unwrap_or_default(),
                duration: duration.round() as u64,
                requester: None,
                attachment: false,
            })
        })
        .collect::<Vec<_>>();
    candidates.sort_by_key(|item| std::cmp::Reverse(score(search, &item.title, &item.uploader)));
    candidates
        .into_iter()
        .next()
        .context("No playable track matched the request.")
}

pub async fn related(seed: &Track, recent: &[String]) -> Result<Track> {
    if let Some(id) = Url::parse(&seed.url).ok().and_then(|url| youtube_id(&url)) {
        let url = format!("https://www.youtube.com/watch?v={id}&list=RD{id}");
        let mut cmd = Command::new(downloader());
        cmd.args([
            "--ignore-config",
            "--flat-playlist",
            "--yes-playlist",
            "--playlist-end",
            "20",
            "--skip-download",
            "--dump-single-json",
            "--socket-timeout",
            "7",
            "--retries",
            "0",
            "--ies",
            EXTRACTORS,
            "--",
            &url,
        ]);
        if let Ok(bytes) = bounded_output(cmd, 2 * 1024 * 1024, 20).await {
            if let Ok(results) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                for candidate in results["entries"].as_array().into_iter().flatten() {
                    let Some(raw) = candidate["url"]
                        .as_str()
                        .or_else(|| candidate["webpage_url"].as_str())
                    else {
                        continue;
                    };
                    let Ok(url) = playable_url(raw) else {
                        continue;
                    };
                    if url == seed.url || recent.contains(&url) {
                        continue;
                    }
                    if let Ok(track) = extract(&url, "").await {
                        return Ok(track);
                    }
                    break;
                }
            }
        }
    }
    let track = extract(
        &format!("ytsearch8:{} songs", seed.uploader),
        &seed.uploader,
    )
    .await?;
    if track.url == seed.url || recent.contains(&track.url) {
        bail!("No new related track was found.");
    }
    Ok(track)
}

pub fn stream(track: &Track) -> Result<Input> {
    let media_url = if track.attachment {
        track.url.clone()
    } else {
        playable_url(&track.url)?
    };
    let mut chain = ChildContainer(Vec::new());
    let mut ffmpeg =
        std::process::Command::new(env::var("FFMPEG_PATH").unwrap_or_else(|_| "ffmpeg".into()));
    ffmpeg.args(["-nostdin", "-hide_banner", "-loglevel", "error"]);
    if track.attachment {
        ffmpeg.args([
            "-rw_timeout",
            "15000000",
            "-protocol_whitelist",
            "https,tls,tcp,httpproxy",
            "-i",
            &media_url,
        ]);
    } else {
        let mut child = std::process::Command::new(downloader())
            .args([
                "--ignore-config",
                "--no-playlist",
                "--socket-timeout",
                "10",
                "--retries",
                "1",
                "--js-runtimes",
                "node",
                "--ies",
                EXTRACTORS,
                "-f",
                "bestaudio/best",
                "-o",
                "-",
                "--",
                &media_url,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("Could not start yt-dlp.")?;
        let pipe = child.stdout.take().context("Missing download pipe.")?;
        chain.0.push(child);
        ffmpeg
            .stdin(pipe)
            .args(["-protocol_whitelist", "pipe", "-i", "pipe:0"]);
    }
    let child = ffmpeg
        .args([
            "-vn", "-t", "7200", "-f", "ogg", "-c:a", "libopus", "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("Could not start FFmpeg.")?;
    chain.0.push(child);
    Ok(chain.into())
}

pub async fn buffer(track: &Track) -> Result<Input> {
    if track.attachment {
        bail!("The upload stream could not be opened.");
    }
    let url = playable_url(&track.url)?;
    let mut cmd = Command::new(downloader());
    cmd.args([
        "--ignore-config",
        "--no-playlist",
        "--socket-timeout",
        "10",
        "--retries",
        "1",
        "--js-runtimes",
        "node",
        "--ies",
        EXTRACTORS,
        "-f",
        "bestaudio[ext=webm]/bestaudio[ext=m4a]",
        "-o",
        "-",
        "--",
        &url,
    ]);
    Ok(bounded_output(cmd, 24 * 1024 * 1024, 90).await?.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_canonical_and_restricted() {
        assert_eq!(
            playable_url("https://youtu.be/abcdefgh123?si=hello").unwrap(),
            "https://www.youtube.com/watch?v=abcdefgh123"
        );
        for url in [
            "file:///example.txt",
            "https://localhost/",
            "https://youtube.com.example.invalid/watch?v=abcdefgh123",
            "https://youtube.com:333/watch?v=abcdefgh123",
            "https://user@youtube.com/watch?v=abcdefgh123",
        ] {
            assert!(playable_url(url).is_err());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn media_subprocess_is_bounded() {
        let mut command = Command::new("sh");
        command.args(["-c", "printf 'a bounded stream'"]);
        assert!(bounded_output(command, 2, 4).await.is_err());
        let mut command = Command::new("sleep");
        command.arg("10");
        assert!(bounded_output(command, 50, 1).await.is_err());
    }

    #[test]
    fn matching_penalizes_unrequested_versions() {
        assert!(
            score("Hello Adele", "Adele Hello Official Video", "AdeleVEVO")
                > score("Hello Adele", "Adele Hello karaoke", "Karaoke")
        );
        assert!(
            score("Hello cover", "Hello cover", "Original artist")
                > score("Hello cover", "Hello", "Singer")
        );
    }
}
