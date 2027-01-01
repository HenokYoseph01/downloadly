//! Plans for finite, independently addressable HLS and DASH segments.
//! More complex layouts continue through the FFmpeg demuxer.
use super::{UNSUPPORTED, preflight};
use reqwest::Url;
use roxmltree::Node;
use std::io;

const MAX_SEGMENTS: usize = 100_000;

pub(super) struct Track {
    pub format: &'static str,
    pub segments: Vec<Url>,
    pub duration: f64,
}

pub(super) struct Plan {
    pub tracks: Vec<Track>,
    pub manifest: String,
}

fn link(base: &Url, path: &str) -> Option<Url> {
    if path.is_empty() || path.len() > 16384 {
        return None;
    }
    let url = base.join(path).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

fn hls_variant(text: &str, height: u32) -> Option<&str> {
    let mut lines = text.lines().map(str::trim);
    let mut variants = Vec::new();
    while let Some(line) = lines.next() {
        if let Some(attrs) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            let resolution = attrs
                .split(',')
                .find_map(|s| s.strip_prefix("RESOLUTION="))?;
            let h = resolution.split_once('x')?.1.parse::<u32>().ok()?;
            let path = lines.next()?;
            if path.starts_with('#') {
                return None;
            }
            variants.push((h, path));
        }
    }
    variants.sort_by_key(|v| v.0);
    variants
        .into_iter()
        .find(|(h, _)| height == 0 || *h == height)
        .map(|v| v.1)
}

fn hls_track(base: &Url, text: &str) -> Option<Track> {
    if !text.contains("#EXT-X-ENDLIST")
        || text.contains("#EXT-X-BYTERANGE")
        || text.contains("#EXT-X-DISCONTINUITY")
        || text.contains("#EXT-X-GAP")
    {
        return None;
    }
    let mut track = Track {
        format: "mpegts",
        segments: vec![],
        duration: 0.,
    };
    let mut pending = false;
    for line in text.lines().map(str::trim) {
        if let Some(attrs) = line.strip_prefix("#EXT-X-MAP:") {
            if !track.segments.is_empty() || attrs.contains("BYTERANGE") {
                return None;
            }
            let path = attrs.split_once("URI=\"")?.1.split_once('"')?.0;
            track.segments.push(link(base, path)?);
            track.format = "mov";
        } else if let Some(info) = line.strip_prefix("#EXTINF:") {
            let d = info.split(',').next()?.parse::<f64>().ok()?;
            if !d.is_finite() || d <= 0. || pending {
                return None;
            }
            track.duration += d;
            pending = true;
        } else if !line.is_empty() && !line.starts_with('#') {
            if !pending || track.segments.len() >= MAX_SEGMENTS {
                return None;
            }
            let url = link(base, line)?;
            if track.format == "mpegts" && !url.path().to_ascii_lowercase().ends_with(".ts") {
                return None;
            }
            track.segments.push(url);
            pending = false;
        }
    }
    (!pending && track.duration > 0.).then_some(track)
}

fn template(pattern: &str, id: &str, bandwidth: &str, number: u64, time: u64) -> Option<String> {
    let mut out = String::new();
    for (i, token) in pattern.split('$').enumerate() {
        if i % 2 == 0 {
            out.push_str(token);
            continue;
        }
        match token {
            "RepresentationID" => out.push_str(id),
            "Bandwidth" => out.push_str(bandwidth),
            "Time" => out.push_str(&time.to_string()),
            "Number" => out.push_str(&number.to_string()),
            "" => out.push('$'),
            _ => {
                let width = token
                    .strip_prefix("Number%0")?
                    .strip_suffix('d')?
                    .parse::<usize>()
                    .ok()?;
                if width > 20 {
                    return None;
                }
                out.push_str(&format!("{number:0width$}"));
            }
        }
        if out.len() > 16384 {
            return None;
        }
    }
    Some(out)
}

fn child<'a, 'b>(parent: Node<'a, 'b>, tag: &str) -> Option<Node<'a, 'b>> {
    parent.children().find(|n| n.has_tag_name(tag))
}

fn dash_track(root: &Url, rep: Node<'_, '_>) -> Option<Track> {
    let mut base = root.clone();
    for node in rep.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if let Some(b) = child(node, "BaseURL") {
            base = link(&base, b.text()?.trim())?;
        }
    }
    let t = child(rep, "SegmentTemplate").or_else(|| child(rep.parent()?, "SegmentTemplate"))?;
    let timeline = child(t, "SegmentTimeline")?;
    let scale = t
        .attribute("timescale")
        .unwrap_or("1")
        .parse::<u64>()
        .ok()?;
    if scale == 0 {
        return None;
    }
    let mut number = t
        .attribute("startNumber")
        .unwrap_or("1")
        .parse::<u64>()
        .ok()?;
    let id = rep.attribute("id")?;
    let rate = rep.attribute("bandwidth").unwrap_or("");
    let build = |pattern: &str, n, time| link(&base, &template(pattern, id, rate, n, time)?);
    let mut segments = vec![build(t.attribute("initialization")?, number, 0)?];
    let media = t.attribute("media")?;
    let mut time = 0u64;
    let mut duration = 0u64;
    for s in timeline.children().filter(|s| s.has_tag_name("S")) {
        let d = s.attribute("d")?.parse::<u64>().ok()?;
        if d == 0 {
            return None;
        }
        if let Some(start) = s.attribute("t") {
            time = start.parse().ok()?;
        }
        let repeat = s.attribute("r").unwrap_or("0").parse::<usize>().ok()?;
        if repeat >= MAX_SEGMENTS - segments.len() {
            return None;
        }
        for _ in 0..=repeat {
            segments.push(build(media, number, time)?);
            number = number.checked_add(1)?;
            time = time.checked_add(d)?;
            duration = duration.checked_add(d)?;
        }
    }
    (duration > 0).then_some(Track {
        format: "mov",
        segments,
        duration: duration as f64 / scale as f64,
    })
}

fn dash(base: &Url, text: &str, height: u32) -> Option<Vec<Track>> {
    let doc = roxmltree::Document::parse(text).ok()?;
    if doc
        .descendants()
        .filter(|n| n.has_tag_name("Period"))
        .count()
        != 1
    {
        return None;
    }
    let mut tracks = Vec::new();
    let reps = doc
        .descendants()
        .filter(|n| n.has_tag_name("Representation"));
    let kind = |n: Node<'_, '_>, k: &str| n.ancestors().any(|a| a.attribute("mimeType") == Some(k));
    if height > 0 {
        let rep = reps.clone().find(|n| {
            kind(*n, "video/mp4")
                && n.attribute("height").and_then(|s| s.parse().ok()) == Some(height)
        })?;
        tracks.push(dash_track(base, rep)?);
    }
    if let Some(audio) = reps.clone().find(|n| kind(*n, "audio/mp4")) {
        tracks.push(dash_track(base, audio)?);
    } else if doc.descendants().any(|n| {
        n.attribute("contentType") == Some("audio")
            || n.attribute("mimeType")
                .is_some_and(|s| s.starts_with("audio/"))
    }) {
        return None;
    }
    (!tracks.is_empty()).then_some(tracks)
}

pub(super) async fn plan(url: &Url, height: u32) -> io::Result<Option<Plan>> {
    let (mut base, mut text) = preflight(url).await?;
    if url.path().to_ascii_lowercase().ends_with(".mpd") {
        return Ok(dash(&base, &text, height).map(|tracks| Plan {
            tracks,
            manifest: text,
        }));
    }
    let mut manifest = text.clone();
    if text.contains("#EXT-X-STREAM-INF:") {
        if text.contains("#EXT-X-MEDIA:") {
            return Ok(None);
        }
        let Some(path) = hls_variant(&text, height) else {
            return Ok(None);
        };
        let variant = link(&base, path).ok_or_else(|| io::Error::other(UNSUPPORTED))?;
        (base, text) = preflight(&variant).await?;
        manifest.push_str(&text);
    }
    Ok(hls_track(&base, &text).map(|track| Plan {
        tracks: vec![track],
        manifest,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn variant_selection_and_boundaries() {
        let text = "#EXT-X-STREAM-INF:RESOLUTION=640x360\nhi.m3u8\n#EXT-X-STREAM-INF:RESOLUTION=320x180\nlo.m3u8";
        assert_eq!(hls_variant(text, 360), Some("hi.m3u8"));
        assert_eq!(hls_variant(text, 0), Some("lo.m3u8"));
        let base = Url::parse("https://example.org/hls/master.m3u8").unwrap();
        let track = hls_track(&base, "#EXTINF:1.5,\npart.ts\n#EXT-X-ENDLIST").unwrap();
        assert_eq!(
            track.segments[0].as_str(),
            "https://example.org/hls/part.ts"
        );
        assert!(hls_track(&base, "#EXTINF:4,\nfile:///tmp/test.ts\n#EXT-X-ENDLIST").is_none());
    }
    #[test]
    fn dash_number_and_time() {
        assert_eq!(
            template(
                "$RepresentationID$-$Number%05d$-$Time$.m4s",
                "vid",
                "",
                4,
                600
            )
            .unwrap(),
            "vid-00004-600.m4s"
        );
        assert!(template("$Number%099999999d$", "v", "", 1, 0).is_none());
    }
}
