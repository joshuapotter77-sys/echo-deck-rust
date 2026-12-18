use anyhow::{bail, Context, Result};
use serde_json::Value;
use url::Url;

const MAX_COLLECTION: usize = 12;

async fn body(http: &reqwest::Client, url: Url) -> Result<Vec<u8>> {
    let mut response = http.get(url).send().await?.error_for_status()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() + bytes.len() > 2 * 1024 * 1024 {
            bail!("Provider metadata exceeded the limit.");
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn seed(title: &Value, artist: &Value) -> Option<String> {
    let title = title.as_str()?.trim();
    let artist = artist.as_str().unwrap_or_default().trim();
    if title.is_empty() {
        return None;
    }
    let title: String = title.chars().take(180).collect();
    let artist: String = artist.chars().take(100).collect();
    if artist.is_empty() || title.to_lowercase().contains(&artist.to_lowercase()) {
        Some(title)
    } else {
        Some(format!("{artist} - {title}"))
    }
}

fn spotify_embed(html: &str) -> Result<Vec<String>> {
    let start = html
        .find("<script id=\"__NEXT_DATA__\"")
        .context("Spotify metadata was absent.")?;
    let text = html[start..]
        .split_once('>')
        .context("Invalid Spotify metadata.")?
        .1
        .split_once("</script>")
        .context("Invalid Spotify metadata.")?
        .0;
    let parsed: Value = serde_json::from_str(text)?;
    let entity = &parsed["props"]["pageProps"]["state"]["data"]["entity"];
    let mut tracks = entity["trackList"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|track| seed(&track["title"], &track["subtitle"]))
        .take(MAX_COLLECTION)
        .collect::<Vec<_>>();
    if tracks.is_empty() {
        if let Some(track) = seed(&entity["title"], &entity["subtitle"]) {
            tracks.push(track);
        }
    }
    Ok(tracks)
}

pub async fn search_terms(http: &reqwest::Client, url: &Url) -> Result<Option<Vec<String>>> {
    let host = url.host_str().unwrap_or_default();
    if !matches!(
        host,
        "open.spotify.com"
            | "play.spotify.com"
            | "music.apple.com"
            | "www.deezer.com"
            | "deezer.com"
    ) {
        return Ok(None);
    }
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        bail!("Use the provider's HTTPS music link.");
    }
    let parts: Vec<_> = url
        .path_segments()
        .into_iter()
        .flatten()
        .filter(|p| !p.is_empty())
        .collect();
    let mut tracks = match host {
        "open.spotify.com" | "play.spotify.com" => {
            let [kind, id] = parts
                .get(parts.len().saturating_sub(2)..)
                .unwrap_or_default()
            else {
                bail!("Invalid Spotify link.");
            };
            if !matches!(*kind, "track" | "album" | "playlist" | "artist")
                || id.len() > 64
                || !id.bytes().all(|c| c.is_ascii_alphanumeric())
            {
                bail!("Use a Spotify music link.");
            }
            let embed = Url::parse(&format!("https://open.spotify.com/embed/{kind}/{id}"))?;
            let mut tracks = Vec::new();
            if let Ok(page) = body(http, embed).await {
                if let Ok(html) = std::str::from_utf8(&page) {
                    tracks = spotify_embed(html).unwrap_or_default();
                }
            }
            if tracks.is_empty() && *kind == "track" {
                let mut endpoint = Url::parse("https://open.spotify.com/oembed")?;
                endpoint.query_pairs_mut().append_pair("url", url.as_str());
                let meta: Value = serde_json::from_slice(&body(http, endpoint).await?)?;
                tracks.extend(seed(&meta["title"], &meta["author_name"]));
            }
            tracks
        }
        "music.apple.com" => {
            let linked = url
                .query_pairs()
                .find(|(name, _)| name == "i")
                .map(|(_, v)| v.into_owned());
            let id = linked
                .as_deref()
                .or_else(|| parts.last().copied())
                .filter(|id| id.bytes().all(|c| c.is_ascii_digit()))
                .context("Use an Apple song or album link.")?;
            let mut endpoint = Url::parse("https://itunes.apple.com/lookup")?;
            endpoint.query_pairs_mut().append_pair("id", id);
            if linked.is_none() && parts.contains(&"album") {
                endpoint
                    .query_pairs_mut()
                    .append_pair("entity", "song")
                    .append_pair("limit", "12");
            }
            let meta: Value = serde_json::from_slice(&body(http, endpoint).await?)?;
            meta["results"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|row| row["wrapperType"] == "track")
                .filter_map(|row| seed(&row["trackName"], &row["artistName"]))
                .take(MAX_COLLECTION)
                .collect()
        }
        _ => {
            let [kind, id] = parts
                .get(parts.len().saturating_sub(2)..)
                .unwrap_or_default()
            else {
                bail!("Invalid Deezer link.");
            };
            if !matches!(*kind, "track" | "album" | "playlist")
                || !id.bytes().all(|c| c.is_ascii_digit())
            {
                bail!("Use a Deezer track, album or playlist link.");
            }
            let endpoint = Url::parse(&format!("https://api.deezer.com/{kind}/{id}"))?;
            let meta: Value = serde_json::from_slice(&body(http, endpoint).await?)?;
            if *kind == "track" {
                seed(&meta["title"], &meta["artist"]["name"])
                    .into_iter()
                    .collect()
            } else {
                meta["tracks"]["data"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|row| seed(&row["title"], &row["artist"]["name"]))
                    .take(MAX_COLLECTION)
                    .collect()
            }
        }
    };
    tracks.retain(|value| !value.is_empty());
    if tracks.is_empty() {
        bail!("Music provider did not return track details.");
    }
    Ok(Some(tracks))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spotify_embed_matches_song_and_artist() {
        let html = r#"<script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"state":{"data":{"entity":{"trackList":[{"title":"One","subtitle":"Artist"},{"title":"Artist - Two","subtitle":"Artist"}]}}}}}}</script>"#;
        assert_eq!(
            spotify_embed(html).unwrap(),
            ["Artist - One", "Artist - Two"]
        );
    }
}
