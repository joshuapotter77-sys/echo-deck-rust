use anyhow::{bail, Context, Result};
use regex::Regex;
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

fn supported_host(host: &str) -> bool {
    matches!(
        host,
        "open.spotify.com"
            | "play.spotify.com"
            | "spotify.link"
            | "link.tospotify.com"
            | "music.apple.com"
            | "www.deezer.com"
            | "deezer.com"
            | "link.deezer.com"
            | "dzr.page.link"
            | "tidal.com"
            | "www.tidal.com"
            | "listen.tidal.com"
            | "music.amazon.com"
            | "music.amazon.co.uk"
            | "music.amazon.com.au"
            | "music.amazon.ca"
            | "music.amazon.de"
            | "pandora.com"
            | "www.pandora.com"
            | "napster.com"
            | "audiomack.com"
            | "www.audiomack.com"
            | "music.yandex.com"
            | "song.link"
            | "album.link"
            | "odesli.co"
            | "geo.music.apple.com"
    )
}

fn allowed_url(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && supported_host(url.host_str().unwrap_or_default())
}

async fn follow_short_link(http: &reqwest::Client, mut url: Url) -> Result<Url> {
    for _ in 0..5 {
        if !allowed_url(&url) {
            bail!("The short link left its supported providers.");
        }
        if !matches!(
            url.host_str(),
            Some(
                "spotify.link"
                    | "link.tospotify.com"
                    | "link.deezer.com"
                    | "dzr.page.link"
                    | "geo.music.apple.com"
            )
        ) {
            return Ok(url);
        }
        let response = http.get(url.clone()).send().await?;
        if !response.status().is_redirection() {
            bail!("The short link did not resolve to a supported provider.");
        }
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .context("Missing redirect target.")?;
        url = url.join(location.to_str()?)?;
    }
    bail!("Too many redirects in that short link.")
}

fn fallback_title(html: &str) -> Result<Vec<String>> {
    let tags = Regex::new(r"(?is)<meta\s+[^>]*>")?;
    let attrs = Regex::new(r#"(?is)(property|name|content)\s*=\s*["']([^"']*)["']"#)?;
    for tag in tags.find_iter(html) {
        let mut title = false;
        let mut content = "";
        for attr in attrs.captures_iter(tag.as_str()) {
            match attr.get(1).unwrap().as_str().to_ascii_lowercase().as_str() {
                "property" | "name" => {
                    title |= matches!(&attr[2], "og:title" | "twitter:title" | "apple:title")
                }
                "content" => content = attr.get(2).unwrap().as_str(),
                _ => {}
            }
        }
        if title && !content.trim().is_empty() {
            let title = content
                .replace("&amp;", "&")
                .replace("&#39;", "'")
                .replace("&quot;", "\"");
            let normalized = title.trim();
            if [
                "tidal",
                "amazon music",
                "apple music",
                "pandora",
                "odesli",
                "audiomack",
                "napster",
            ]
            .iter()
            .any(|brand| normalized.eq_ignore_ascii_case(brand))
            {
                continue;
            }
            return Ok(vec![normalized.chars().take(240).collect()]);
        }
    }
    bail!("The provider page did not expose track details.")
}

pub async fn search_terms(http: &reqwest::Client, url: &Url) -> Result<Option<Vec<String>>> {
    if !supported_host(url.host_str().unwrap_or_default()) {
        return Ok(None);
    }
    if !allowed_url(url) {
        bail!("Use the provider's HTTPS music link.");
    }
    let url = follow_short_link(http, url.clone()).await?;
    let host = url.host_str().unwrap_or_default();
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
            if parts.contains(&"playlist") {
                let bytes = body(http, url.clone()).await?;
                return Ok(Some(fallback_title(std::str::from_utf8(&bytes)?)?));
            }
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
        "deezer.com" | "www.deezer.com" => {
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
        _ => {
            let bytes = body(http, url.clone()).await?;
            fallback_title(std::str::from_utf8(&bytes)?)?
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
