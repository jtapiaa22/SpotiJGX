//! Letras sincronizadas de LRCLIB, un servicio libre: Spotify no las ofrece a otras apps.

use serde::Deserialize;

const API: &str = "https://lrclib.net/api";
/// Diferencia de duración con la que una letra todavía va a tiempo.
const TOLERANCE: f64 = 2.5;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Song {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub seconds: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Lyrics {
    /// Milisegundos en los que empieza cada línea, en orden.
    Synced(Vec<(f64, String)>),
    Plain(Vec<String>),
    Instrumental,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Record {
    duration: f64,
    instrumental: bool,
    plain_lyrics: Option<String>,
    synced_lyrics: Option<String>,
}

/// `None` si el servicio no la tiene.
pub fn find(song: &Song) -> Result<Option<Lyrics>, String> {
    find_at(API, song)
}

fn find_at(base: &str, song: &Song) -> Result<Option<Lyrics>, String> {
    let http = crate::api::agent();
    let get = |path: &str, query: &[(&str, &str)]| {
        let mut request = http.get(format!("{base}/{path}")).header("User-Agent", "SpotyJGX");
        for (name, value) in query {
            request = request.query(name, value);
        }
        request.call().map_err(|error| error.to_string())
    };
    let seconds = song.seconds.round().to_string();
    let exact = [
        ("track_name", song.title.as_str()),
        ("artist_name", &song.artist),
        ("album_name", &song.album),
        ("duration", &seconds),
    ];
    let mut response = get("get", &exact)?;
    if response.status().is_success() {
        let record: Record = response.body_mut().read_json().map_err(|error| error.to_string())?;
        if let Some(lyrics) = choose(vec![record], song.seconds) {
            return Ok(Some(lyrics));
        }
    } else if response.status().as_u16() != 404 {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }
    // Los títulos de Spotify suelen traer agregados ("- Remastered 2011") que el servicio no conoce.
    let loose = [("track_name", plain_title(&song.title)), ("artist_name", song.artist.as_str())];
    let mut response = get("search", &loose)?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }
    let records = response.body_mut().read_json().map_err(|error| error.to_string())?;
    Ok(choose(records, song.seconds))
}

fn plain_title(title: &str) -> &str {
    let end = [" - ", " (", " ["].iter().filter_map(|mark| title.find(mark)).min().unwrap_or(title.len());
    if end == 0 { title } else { &title[..end] }
}

/// Primero una sincronizada que dure lo mismo; si no hay, cualquiera sirve para leer.
fn choose(mut records: Vec<Record>, seconds: f64) -> Option<Lyrics> {
    let distance = |record: &Record| (record.duration - seconds).abs();
    records.sort_by(|a, b| distance(a).total_cmp(&distance(b)));
    let near = |record: &&Record| distance(record) <= TOLERANCE;
    let synced = records.iter().filter(near).find_map(|record| {
        let lines = parse(record.synced_lyrics.as_deref()?);
        (!lines.is_empty()).then_some(Lyrics::Synced(lines))
    });
    let plain = || {
        records.iter().find_map(|record| {
            let text = record.plain_lyrics.as_deref()?.trim();
            (!text.is_empty()).then(|| Lyrics::Plain(text.lines().map(|line| line.trim().to_owned()).collect()))
        })
    };
    let instrumental = || records.iter().filter(near).any(|r| r.instrumental).then_some(Lyrics::Instrumental);
    synced.or_else(instrumental).or_else(plain)
}

/// Formato LRC: `[mm:ss.cc] texto`, a veces con varias marcas para una misma línea.
fn parse(text: &str) -> Vec<(f64, String)> {
    let mut lines = Vec::new();
    for line in text.lines() {
        let mut rest = line.trim();
        let mut starts = Vec::new();
        while let Some((stamp, after)) = rest.strip_prefix('[').and_then(|inner| inner.split_once(']')) {
            let Some(start) = milliseconds(stamp) else { break };
            starts.push(start);
            rest = after.trim_start();
        }
        lines.extend(starts.into_iter().map(|start| (start, rest.trim_end().to_owned())));
    }
    lines.sort_by(|a, b| a.0.total_cmp(&b.0));
    lines
}

fn milliseconds(stamp: &str) -> Option<f64> {
    let (minutes, seconds) = stamp.split_once(':')?;
    let (minutes, seconds): (u32, f64) = (minutes.parse().ok()?, seconds.parse().ok()?);
    (seconds.is_finite() && seconds >= 0.0).then(|| (f64::from(minutes) * 60.0 + seconds) * 1000.0)
}

/// Línea que suena en `now`, o -1 antes de la primera.
pub fn line_at(starts: &[f64], now: f64) -> i32 {
    starts.partition_point(|start| *start <= now) as i32 - 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(duration: f64, synced: Option<&str>, plain: Option<&str>) -> Record {
        Record {
            duration,
            instrumental: false,
            plain_lyrics: plain.map(str::to_owned),
            synced_lyrics: synced.map(str::to_owned),
        }
    }

    #[test]
    fn lee_marcas_de_tiempo() {
        let lines = parse("[ar: Alguien]\n[00:12.50] uno\n[01:02.00][00:05.00] coro\n[00:20.00]\nsuelta");
        let expected = [(5000.0, "coro"), (12500.0, "uno"), (20000.0, ""), (62000.0, "coro")];
        assert_eq!(lines, expected.map(|(start, text)| (start, text.to_owned())));
        let starts: Vec<f64> = lines.iter().map(|line| line.0).collect();
        assert_eq!([0.0, 5000.0, 19999.0, 90000.0].map(|now| line_at(&starts, now)), [-1, 0, 1, 3]);
    }

    #[test]
    fn solo_sincroniza_si_dura_lo_mismo() {
        let records = || vec![record(250.0, Some("[00:01.00] lejos"), Some("lejos")), record(201.0, Some("[00:01.00] cerca"), None)];
        assert_eq!(choose(records(), 200.0), Some(Lyrics::Synced(vec![(1000.0, "cerca".into())])));
        assert_eq!(choose(records(), 245.0), Some(Lyrics::Plain(vec!["lejos".into()])));
        assert_eq!(choose(vec![], 200.0), None);
    }

    #[test]
    fn limpia_agregados_del_titulo() {
        assert_eq!(plain_title("Tema - Remastered 2011"), "Tema");
        assert_eq!(plain_title("Tema (feat. Otra) - En Vivo"), "Tema");
        assert_eq!(plain_title("Tema"), "Tema");
    }
}
