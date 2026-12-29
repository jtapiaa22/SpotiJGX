//! Web API de Spotify: inicio de sesión (PKCE), biblioteca, búsqueda y reproducción con posición.

use crate::config;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const API: &str = "https://api.spotify.com/v1";
/// Temas que admite Spotify en cada pedido para cambiar una playlist.
const MAX_ITEMS: usize = 100;
/// Páginas de 50 que se sortean para el aleatorio: alcanzan para llenar la cola sin gastar mucha cuota.
const SAMPLE_PAGES: usize = 4;
const TOKEN_URL: &str = "https://accounts.spotify.com/api/token";
/// Debe figurar tal cual en el dashboard. Con PKCE, Spotify acepta otro puerto si este está ocupado.
pub const REDIRECT_PORT: u16 = 8898;
const SCOPES: &str = "user-library-read user-library-modify playlist-read-private \
    playlist-read-collaborative playlist-modify-private playlist-modify-public \
    user-read-playback-state user-modify-playback-state user-read-recently-played \
    user-top-read user-follow-read user-follow-modify";

#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    /// Hay que volver a iniciar sesión.
    Login,
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Login => f.write_str("La sesión de Spotify venció. Volvé a conectarte."),
            Self::Other(text) => f.write_str(text),
        }
    }
}

fn other(text: impl Into<String>) -> Error {
    Error::Other(text.into())
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Track,
    Album,
    Artist,
    Playlist,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Track => "track",
            Self::Album => "album",
            Self::Artist => "artist",
            Self::Playlist => "playlist",
        }
    }
}

/// Artista o álbum al que se puede ir desde un tema.
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub name: String,
    pub uri: String,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub kind: Kind,
    pub uri: String,
    pub title: String,
    pub subtitle: String,
    pub album: String,
    /// Vacío si no se sabe o si es un podcast.
    pub album_uri: String,
    /// Solo los que tienen página propia en Spotify.
    pub artists: Vec<Link>,
    pub duration_ms: u32,
    /// Posición real dentro del álbum o la playlist, contando los ítems que no se muestran.
    pub position: u32,
    pub thumb: Option<String>,
    pub cover: Option<String>,
    /// Playlist propia o colaborativa: se le pueden agregar y quitar temas.
    pub editable: bool,
    pub pinned: bool,
}

impl Item {
    pub fn id(&self) -> &str {
        self.uri.rsplit(':').next().unwrap_or_default()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum View {
    Liked,
    Albums,
    Recent,
    Top,
    Playlist(String),
    Album(String),
    Artist(String),
    Search(String, Kind),
}

#[derive(Clone, Debug, Default)]
pub struct Page {
    pub items: Vec<Item>,
    pub total: u32,
    pub next: Option<u32>,
}

// --- Formas del JSON: solo los campos que se usan ---

#[derive(Deserialize)]
struct Paging<T> {
    #[serde(default = "Vec::new")]
    items: Vec<T>,
    next: Option<String>,
    #[serde(default)]
    total: u32,
}

#[derive(Default, Deserialize)]
struct Picture {
    url: String,
    width: Option<u32>,
}

#[derive(Deserialize)]
struct Named {
    name: Option<String>,
    uri: Option<String>,
}

#[derive(Deserialize)]
struct Track {
    uri: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    duration_ms: u32,
    #[serde(default)]
    artists: Vec<Named>,
    album: Option<Album>,
    show: Option<Album>,
}

#[derive(Deserialize)]
struct Album {
    /// Los archivos locales no tienen.
    uri: Option<String>,
    #[serde(default)]
    name: String,
    #[serde(default)]
    artists: Vec<Named>,
    images: Option<Vec<Picture>>,
    release_date: Option<String>,
}

#[derive(Deserialize)]
struct Artist {
    uri: String,
    name: String,
    images: Option<Vec<Picture>>,
}

#[derive(Deserialize)]
struct Playlist {
    uri: String,
    #[serde(default)]
    name: String,
    images: Option<Vec<Picture>>,
    owner: Option<Owner>,
    #[serde(default)]
    collaborative: bool,
}

#[derive(Deserialize)]
struct Owner {
    #[serde(default)]
    id: String,
    display_name: Option<String>,
}

#[derive(Deserialize)]
struct PlaylistEntry {
    item: Option<Track>,
}

#[derive(Deserialize)]
struct SavedTrack {
    track: Option<Track>,
}

#[derive(Deserialize)]
struct SavedAlbum {
    album: Album,
}

fn join(names: &[Named]) -> String {
    let names: Vec<&str> = names.iter().filter_map(|n| n.name.as_deref()).collect();
    names.join(", ")
}

fn links(names: Vec<Named>) -> Vec<Link> {
    (names.into_iter())
        .filter_map(|n| Some(Link { name: n.name?, uri: n.uri? }))
        .filter(|link| link.uri.starts_with("spotify:artist:"))
        .collect()
}

/// Elige miniatura (la más chica que alcance) y carátula mediana, para no bajar imágenes de más.
fn pictures(images: Option<Vec<Picture>>) -> (Option<String>, Option<String>) {
    let mut images = images.unwrap_or_default();
    images.sort_by_key(|p| p.width.unwrap_or(640));
    let pick = |min: u32| {
        images.iter().find(|p| p.width.unwrap_or(640) >= min).or(images.last()).map(|p| p.url.clone())
    };
    (pick(60), pick(300))
}

impl Track {
    fn item(self, position: u32) -> Item {
        let album_uri = self.album.as_ref().and_then(|a| a.uri.clone()).unwrap_or_default();
        let source = self.album.or(self.show);
        let (album, images) = source.map(|a| (a.name, a.images)).unwrap_or_default();
        let (thumb, cover) = pictures(images);
        Item {
            kind: Kind::Track,
            uri: self.uri,
            title: self.name,
            subtitle: join(&self.artists),
            album,
            album_uri,
            artists: links(self.artists),
            duration_ms: self.duration_ms,
            position,
            thumb,
            cover,
            editable: false,
            pinned: false,
        }
    }
}

fn collection(kind: Kind, uri: String, title: String, subtitle: String, images: Option<Vec<Picture>>) -> Item {
    let (thumb, cover) = pictures(images);
    Item {
        kind,
        uri,
        title,
        subtitle,
        album: String::new(),
        album_uri: String::new(),
        artists: Vec::new(),
        duration_ms: 0,
        position: 0,
        thumb,
        cover,
        editable: false,
        pinned: false,
    }
}

impl Album {
    fn item(self) -> Item {
        let year = self.release_date.as_deref().and_then(|d| d.get(..4)).unwrap_or_default();
        let artists = join(&self.artists);
        let subtitle = if year.is_empty() { artists } else { format!("{artists} · {year}") };
        collection(Kind::Album, self.uri.unwrap_or_default(), self.name, subtitle, self.images)
    }
}

impl Playlist {
    fn item(self) -> Item {
        let owner = self.owner.and_then(|o| o.display_name).unwrap_or_default();
        collection(Kind::Playlist, self.uri, self.name, owner, self.images)
    }

    fn library_item(self, me: &str) -> Item {
        let editable = self.collaborative || self.owner.as_ref().is_some_and(|o| o.id == me);
        Item { editable, ..self.item() }
    }
}

/// Convierte una página conservando la posición original de cada elemento.
fn page<T>(raw: Paging<T>, offset: u32, mut convert: impl FnMut(T, u32) -> Option<Item>) -> Page {
    let count = raw.items.len() as u32;
    let next = (raw.next.is_some() && count > 0).then_some(offset + count);
    let items = (offset..).zip(raw.items).filter_map(|(position, entry)| convert(entry, position)).collect();
    Page { items, total: raw.total, next }
}

// --- Cliente ---

struct Token {
    access: String,
    expires: Instant,
}

#[derive(Deserialize)]
struct TokenReply {
    access_token: String,
    expires_in: u64,
    refresh_token: Option<String>,
}

pub struct Api {
    http: ureq::Agent,
    /// Dirección de la API; las pruebas la cambian por un servidor local.
    base: String,
    client_id: Mutex<String>,
    token: Mutex<Option<Token>>,
    device: Mutex<Option<String>>,
}

pub fn agent() -> ureq::Agent {
    agent_with(Duration::from_secs(20))
}

pub fn agent_with(limit: Duration) -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(limit))
        .tls_config(
            TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build(),
        )
        .build()
        .into()
}

impl Api {
    pub fn new(client_id: String) -> Self {
        Self { http: agent(), base: API.into(), client_id: Mutex::new(client_id), token: Mutex::new(None), device: Mutex::new(None) }
    }

    pub fn has_session(&self) -> bool {
        !self.client_id.lock().unwrap().is_empty() && config::load_refresh_token().is_some()
    }

    /// Abre el navegador, espera la redirección local y guarda la sesión.
    pub fn login(&self, client_id: &str) -> Result<()> {
        let listener = TcpListener::bind(("127.0.0.1", REDIRECT_PORT))
            .or_else(|_| TcpListener::bind(("127.0.0.1", 0)))
            .map_err(|e| other(format!("No se pudo abrir el puerto local: {e}")))?;
        let port = listener.local_addr().map_err(|e| other(e.to_string()))?.port();
        let redirect = format!("http://127.0.0.1:{port}/callback");
        let verifier = random_string()?;
        let state = random_string()?;
        let url = format!(
            "https://accounts.spotify.com/authorize?response_type=code&code_challenge_method=S256\
             &client_id={}&redirect_uri={}&state={state}&scope={}&code_challenge={}",
            encode(client_id),
            encode(&redirect),
            encode(SCOPES),
            challenge(&verifier),
        );
        open::that_detached(url).map_err(|e| other(format!("No se pudo abrir el navegador: {e}")))?;
        let code = wait_for_code(&listener, &state)?;
        let reply = self.token_request(&[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", &redirect),
            ("client_id", client_id),
            ("code_verifier", &verifier),
        ])?;
        *self.client_id.lock().unwrap() = client_id.to_owned();
        self.store(reply)?;
        Ok(())
    }

    fn token_request(&self, form: &[(&str, &str)]) -> Result<TokenReply> {
        let mut response = self
            .http
            .post(TOKEN_URL)
            .send_form(form.iter().copied())
            .map_err(|e| other(format!("Sin conexión con Spotify: {e}")))?;
        let status = response.status().as_u16();
        if status == 200 {
            return response.body_mut().read_json().map_err(|e| other(e.to_string()));
        }
        let body: Value = response.body_mut().read_json().unwrap_or_default();
        match body["error"].as_str().unwrap_or_default() {
            "invalid_grant" => Err(Error::Login),
            "invalid_client" => Err(other("Spotify no reconoce ese Client ID. Revisalo en el dashboard.")),
            _ => Err(other(format!("Spotify rechazó el inicio de sesión (HTTP {status})."))),
        }
    }

    fn store(&self, reply: TokenReply) -> Result<String> {
        if let Some(refresh) = &reply.refresh_token {
            config::save_refresh_token(refresh)
                .map_err(|e| other(format!("No se pudo guardar la sesión: {e}")))?;
        }
        let expires = Instant::now() + Duration::from_secs(reply.expires_in.saturating_sub(60));
        *self.token.lock().unwrap() = Some(Token { access: reply.access_token.clone(), expires });
        Ok(reply.access_token)
    }

    fn access_token(&self, rejected: Option<&str>) -> Result<String> {
        // Un solo hilo renueva por vez: el refresh token rota y usarlo dos veces lo invalida.
        static REFRESH: Mutex<()> = Mutex::new(());
        let _guard = REFRESH.lock().unwrap();
        if let Some(token) = self.token.lock().unwrap().as_ref()
            && token.expires > Instant::now()
            && rejected != Some(token.access.as_str())
        {
            return Ok(token.access.clone());
        }
        let refresh = config::load_refresh_token().ok_or(Error::Login)?;
        let client_id = self.client_id.lock().unwrap().clone();
        let form =
            [("grant_type", "refresh_token"), ("refresh_token", refresh.as_str()), ("client_id", client_id.as_str())];
        match self.token_request(&form) {
            Ok(reply) => self.store(reply),
            Err(Error::Login) => {
                config::clear_refresh_token();
                Err(Error::Login)
            }
            Err(error) => Err(error),
        }
    }

    fn request(&self, method: &str, path: &str, body: Option<&Value>) -> Result<ureq::Body> {
        let url = format!("{}{path}", self.base);
        let mut token = self.access_token(None)?;
        let mut renewed = false;
        let mut waits = 0;
        loop {
            let auth = format!("Bearer {token}");
            let result = match (method, body) {
                ("GET", _) => self.http.get(&url).header("Authorization", &auth).call(),
                ("DELETE", Some(body)) => {
                    self.http.delete(&url).header("Authorization", &auth).force_send_body().send_json(body)
                }
                ("POST", Some(body)) => self.http.post(&url).header("Authorization", &auth).send_json(body),
                ("DELETE", None) => self.http.delete(&url).header("Authorization", &auth).call(),
                (_, Some(body)) => self.http.put(&url).header("Authorization", &auth).send_json(body),
                (_, None) => self.http.put(&url).header("Authorization", &auth).send_empty(),
            };
            let mut response = result.map_err(|e| other(format!("Sin conexión con Spotify: {e}")))?;
            let status = response.status().as_u16();
            match status {
                200..=299 => return Ok(response.into_body()),
                401 if !renewed => {
                    renewed = true;
                    token = self.access_token(Some(&token))?;
                }
                401 => return Err(Error::Login),
                429 => {
                    let header = response.headers().get("retry-after").and_then(|v| v.to_str().ok());
                    let wait: u64 = header.and_then(|v| v.parse().ok()).unwrap_or(1);
                    let detail: Value = response.body_mut().read_json().unwrap_or_default();
                    let quota = detail["error"]["reason"] == "QUOTA_EXCEEDED";
                    if quota || waits >= 3 || wait > 10 {
                        let minutes = wait.div_ceil(60);
                        return Err(other(format!(
                            "Spotify limitó las consultas. Probá de nuevo en unos {minutes} min."
                        )));
                    }
                    waits += 1;
                    std::thread::sleep(Duration::from_secs(wait));
                }
                _ => {
                    let detail: Value = response.body_mut().read_json().unwrap_or_default();
                    let message = detail["error"]["message"].as_str().unwrap_or("sin detalle");
                    return Err(other(match status {
                        403 => format!("Spotify no permite esta acción: {message}"),
                        404 if path.starts_with("/me/player") => format!("Spotify no pudo usar este dispositivo: {message}"),
                        404 => "Spotify no ofrece este contenido a apps personales.".into(),
                        _ => format!("Error de Spotify (HTTP {status}): {message}"),
                    }));
                }
            }
        }
    }

    fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.request("GET", path, None)?
            .read_json()
            .map_err(|e| other(format!("Respuesta inesperada de Spotify: {e}")))
    }

    pub fn fetch(&self, view: &View, offset: u32) -> Result<Page> {
        let track = |t: Track, position| Some(t.item(position));
        Ok(match view {
            View::Liked => {
                let raw = self.get::<Paging<SavedTrack>>(&format!("/me/tracks?limit=50&offset={offset}"))?;
                page(raw, offset, |s, p| s.track.map(|t| t.item(p)))
            }
            View::Albums => {
                let raw = self.get::<Paging<SavedAlbum>>(&format!("/me/albums?limit=50&offset={offset}"))?;
                page(raw, offset, |s, _| Some(s.album.item()))
            }
            View::Recent => {
                let raw = self.get::<Paging<SavedTrack>>("/me/player/recently-played?limit=50")?;
                let mut seen = std::collections::HashSet::new();
                let mut recent = page(raw, 0, |s, p| s.track.map(|t| t.item(p)));
                recent.items.retain(|item| seen.insert(item.uri.clone()));
                recent.total = recent.items.len() as u32;
                recent.next = None;
                recent
            }
            View::Top => {
                let raw = self.get::<Paging<Track>>(&format!("/me/top/tracks?limit=50&offset={offset}"))?;
                page(raw, offset, track)
            }
            View::Playlist(id) => {
                let fields = "total,next,items(item(uri,name,duration_ms,artists(name,uri),album(name,uri,images),show(name,images)))";
                let path = format!(
                    "/playlists/{id}/items?limit=100&offset={offset}&additional_types=track,episode&fields={}",
                    encode(fields)
                );
                page(self.get::<Paging<PlaylistEntry>>(&path)?, offset, |e, p| e.item.map(|t| t.item(p)))
            }
            View::Album(id) => {
                let raw = self.get::<Paging<Track>>(&format!("/albums/{id}/tracks?limit=50&offset={offset}"))?;
                page(raw, offset, track)
            }
            View::Artist(id) => {
                let path =
                    format!("/artists/{id}/albums?include_groups=album,single&limit=10&offset={offset}");
                page(self.get::<Paging<Album>>(&path)?, offset, |a, _| Some(a.item()))
            }
            View::Search(query, kind) => self.search(query, *kind, offset)?,
        })
    }

    /// Temas repartidos al azar por toda la lista, sin bajarla completa: a lo sumo `SAMPLE_PAGES` + 1 consultas.
    pub fn sample(&self, view: &View) -> Result<Vec<Item>> {
        let first = self.fetch(view, 0)?;
        let Some(size) = first.next else { return Ok(first.items) };
        let mut pages: Vec<u32> = (0..first.total.div_ceil(size)).collect();
        if pages.len() > SAMPLE_PAGES + 1 {
            shuffle(&mut pages);
            pages.truncate(SAMPLE_PAGES);
        }
        let mut items = Vec::new();
        if pages.contains(&0) {
            items = first.items;
        }
        for page in pages.into_iter().filter(|page| *page != 0) {
            items.extend(self.fetch(view, page * size)?.items);
        }
        Ok(items)
    }

    /// Foto de un artista; los temas solo traen su nombre.
    pub fn artist_picture(&self, id: &str) -> Result<Option<String>> {
        Ok(pictures(self.get::<Artist>(&format!("/artists/{id}"))?.images).1)
    }

    fn search(&self, query: &str, kind: Kind, offset: u32) -> Result<Page> {
        let name = kind.name();
        let path = format!("/search?q={}&type={name}&limit=10&offset={offset}", encode(query));
        let mut raw: Value = self.get(&path)?;
        let section = raw[format!("{name}s")].take();
        search_page(section, kind, offset).map_err(|e| other(format!("Respuesta inesperada de Spotify: {e}")))
    }

    pub fn playlists(&self) -> Result<Vec<Item>> {
        #[derive(Deserialize)]
        struct Me {
            id: String,
        }
        let me = self.get::<Me>("/me")?.id;
        let mut all = Vec::new();
        let mut offset = Some(0);
        while let Some(from) = offset {
            // La API puede devolver huecos `null` entre las playlists.
            let raw = self.get::<Paging<Option<Playlist>>>(&format!("/me/playlists?limit=50&offset={from}"))?;
            let batch = page(raw, from, |p, _| p.map(|p| p.library_item(&me)));
            all.extend(batch.items);
            offset = batch.next.filter(|next| *next < 1000);
        }
        Ok(all)
    }

    /// Crea una playlist privada y vacía.
    pub fn create_playlist(&self, name: &str) -> Result<Item> {
        let body = json!({ "name": name, "public": false });
        let unexpected = |e: String| other(format!("Respuesta inesperada de Spotify: {e}"));
        let mut raw: Value =
            self.request("POST", "/me/playlists", Some(&body))?.read_json().map_err(|e| unexpected(e.to_string()))?;
        // La documentación solo asegura el id. Fallar acá llevaría a crearla dos veces.
        if let (true, Some(id)) = (raw["uri"].is_null(), raw["id"].as_str()) {
            raw["uri"] = format!("spotify:playlist:{id}").into();
        }
        let created: Playlist = serde_json::from_value(raw).map_err(|e| unexpected(e.to_string()))?;
        Ok(Item { editable: true, ..created.item() })
    }

    /// Agrega al final los que todavía no están, sin repetir, y devuelve cuántos fueron:
    /// Spotify no lo controla y los duplicaría.
    pub fn add_to_playlist(&self, id: &str, uris: &[String]) -> Result<usize> {
        let mut seen = std::collections::HashSet::new();
        let mut missing: Vec<String> = uris.iter().filter(|uri| seen.insert(*uri)).cloned().collect();
        let mut offset = Some(0);
        while let Some(from) = offset {
            let fields = encode("next,items(item(uri))");
            let path = format!(
                "/playlists/{id}/items?limit=100&offset={from}&additional_types=track,episode&fields={fields}"
            );
            let raw: Value = self.get(&path)?;
            let items = raw["items"].as_array().map(Vec::as_slice).unwrap_or_default();
            missing.retain(|uri| !items.iter().any(|entry| entry["item"]["uri"] == uri.as_str()));
            if missing.is_empty() {
                return Ok(0);
            }
            offset = (raw["next"].is_string() && !items.is_empty()).then_some(from + items.len() as u32);
        }
        self.insert_in_playlist(id, &missing, None)?;
        Ok(missing.len())
    }

    pub fn insert_in_playlist(&self, id: &str, uris: &[String], position: Option<u32>) -> Result<()> {
        for (index, uris) in uris.chunks(MAX_ITEMS).enumerate() {
            let mut body = json!({ "uris": uris });
            if let Some(position) = position {
                body["position"] = (position + (index * MAX_ITEMS) as u32).into();
            }
            self.request("POST", &format!("/playlists/{id}/items"), Some(&body))?;
        }
        Ok(())
    }

    /// Quita todas las apariciones de cada tema.
    pub fn remove_from_playlist(&self, id: &str, uris: &[String]) -> Result<()> {
        for uris in uris.chunks(MAX_ITEMS) {
            let items: Vec<Value> = uris.iter().map(|uri| json!({ "uri": uri })).collect();
            self.request("DELETE", &format!("/playlists/{id}/items"), Some(&json!({ "items": items })))?;
        }
        Ok(())
    }

    pub fn is_saved(&self, uri: &str) -> Result<bool> {
        let saved: Vec<bool> = self.get(&format!("/me/library/contains?uris={}", encode(uri)))?;
        Ok(saved.first().copied().unwrap_or(false))
    }

    pub fn set_saved(&self, uri: &str, saved: bool) -> Result<()> {
        let method = if saved { "PUT" } else { "DELETE" };
        self.request(method, &format!("/me/library?uris={}", encode(uri)), None).map(drop)
    }

    /// Reproduce una lista desde un punto exacto, algo que el WebSocket del motor no permite.
    pub fn play(&self, device_name: &str, body: &Value) -> Result<()> {
        let cached = self.device.lock().unwrap().clone();
        if let Some(id) = cached
            && self.request("PUT", &format!("/me/player/play?device_id={}", encode(&id)), Some(body)).is_ok()
        {
            return Ok(());
        }
        let id = self.find_device(device_name)?;
        self.request("PUT", &format!("/me/player/play?device_id={}", encode(&id)), Some(body))?;
        *self.device.lock().unwrap() = Some(id);
        Ok(())
    }

    fn find_device(&self, name: &str) -> Result<String> {
        let raw: Value = self.get("/me/player/devices")?;
        raw["devices"]
            .as_array()
            .and_then(|devices| devices.iter().find(|d| d["name"] == name))
            .and_then(|d| d["id"].as_str())
            .map(str::to_owned)
            .ok_or_else(|| other("Spotify todavía no ve este dispositivo."))
    }
}

/// Mezcla en el lugar (Fisher-Yates).
pub fn shuffle<T>(items: &mut [T]) {
    for last in (1..items.len()).rev() {
        items.swap(last, getrandom::u32().unwrap_or(0) as usize % (last + 1));
    }
}

pub fn play_context(uri: &str, position: u32) -> Value {
    json!({ "context_uri": uri, "offset": { "position": position }, "position_ms": 0 })
}

pub fn play_uris(uris: &[String]) -> Value {
    json!({ "uris": uris, "position_ms": 0 })
}

fn search_page(section: Value, kind: Kind, offset: u32) -> serde_json::Result<Page> {
    if section.is_null() {
        return Ok(Page::default());
    }
    Ok(match kind {
        Kind::Track => {
            page(serde_json::from_value::<Paging<Option<Track>>>(section)?, offset, |t, p| t.map(|t| t.item(p)))
        }
        Kind::Album => {
            page(serde_json::from_value::<Paging<Option<Album>>>(section)?, offset, |a, _| a.map(Album::item))
        }
        Kind::Artist => page(serde_json::from_value::<Paging<Option<Artist>>>(section)?, offset, |a, _| {
            a.map(|a| collection(Kind::Artist, a.uri, a.name, "Artista".into(), a.images))
        }),
        Kind::Playlist => {
            page(serde_json::from_value::<Paging<Option<Playlist>>>(section)?, offset, |p, _| p.map(Playlist::item))
        }
    })
}

fn random_string() -> Result<String> {
    let mut bytes = [0u8; 48];
    getrandom::fill(&mut bytes).map_err(|e| other(e.to_string()))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn wait_for_code(listener: &TcpListener, state: &str) -> Result<String> {
    listener.set_nonblocking(true).map_err(|e| other(e.to_string()))?;
    let deadline = Instant::now() + Duration::from_secs(300);
    while Instant::now() < deadline {
        let Ok((mut stream, _)) = listener.accept() else {
            std::thread::sleep(Duration::from_millis(150));
            continue;
        };
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut line = String::new();
        let _ = BufReader::new(&stream).read_line(&mut line);
        let Some(outcome) = parse_callback(&line, state) else {
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            continue;
        };
        let text = if outcome.is_ok() {
            "Listo, ya podés volver a SpotyJGX."
        } else {
            "No se completó el inicio de sesión. Volvé a SpotyJGX e intentá de nuevo."
        };
        let html = format!(
            "<!doctype html><meta charset=utf-8><title>SpotyJGX</title>\
             <body style='background:#0d0e12;color:#f2f0ea;font:18px system-ui;display:grid;place-items:center;height:90vh'>{text}"
        );
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
            html.len()
        );
        return outcome;
    }
    Err(other("Se agotó el tiempo para iniciar sesión."))
}

/// `None` si el pedido no es nuestra redirección (por ejemplo, el favicon o un `state` ajeno).
fn parse_callback(request_line: &str, state: &str) -> Option<Result<String>> {
    let target = request_line.strip_prefix("GET ")?.split(' ').next()?;
    let query = target.strip_prefix("/callback?")?;
    let value = |name: &str| query.split('&').find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='));
    if value("state") != Some(state) {
        return None;
    }
    Some(match value("code") {
        Some(code) => Ok(code.to_owned()),
        None => Err(other("Se canceló el permiso en Spotify.")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_segun_rfc7636() {
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        assert!((43..=128).contains(&random_string().unwrap().len()));
    }

    #[test]
    fn callback_exige_state() {
        assert_eq!(parse_callback("GET /callback?code=abc&state=s HTTP/1.1", "s"), Some(Ok("abc".into())));
        assert_eq!(parse_callback("GET /callback?code=abc&state=x HTTP/1.1", "s"), None);
        assert_eq!(parse_callback("GET /favicon.ico HTTP/1.1", "s"), None);
        assert!(matches!(parse_callback("GET /callback?error=access_denied&state=s HTTP/1.1", "s"), Some(Err(_))));
    }

    #[test]
    fn playlist_conserva_posiciones_con_huecos() {
        let raw: Paging<PlaylistEntry> = serde_json::from_str(
            r#"{"total":250,"next":"x","items":[{"item":null},{"item":{"uri":"spotify:track:1","name":"T",
            "duration_ms":1000,"artists":[{"name":"A"},{"name":null}],"album":{"name":"Al","images":[
            {"url":"big","width":640},{"url":"mid","width":300},{"url":"tiny","width":64}]}}}]}"#,
        )
        .unwrap();
        let page = page(raw, 100, |e, p| e.item.map(|t| t.item(p)));
        assert_eq!((page.total, page.next), (250, Some(102)));
        let item = &page.items[0];
        assert_eq!((item.position, item.id(), item.subtitle.as_str()), (101, "1", "A"));
        assert_eq!((item.thumb.as_deref(), item.cover.as_deref()), (Some("tiny"), Some("mid")));
    }

    /// Atiende `replies.len()` pedidos y devuelve la línea y el cuerpo de cada uno.
    fn serve(replies: Vec<&'static str>) -> (Api, std::thread::JoinHandle<Vec<(String, String)>>) {
        use std::io::Read;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut api = Api::new("id".into());
        api.base = format!("http://{}", listener.local_addr().unwrap());
        *api.token.lock().unwrap() =
            Some(Token { access: "t".into(), expires: Instant::now() + Duration::from_secs(60) });
        let server = std::thread::spawn(move || {
            let answer = |reply: &str| {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut request, mut size) = (String::new(), 0);
                reader.read_line(&mut request).unwrap();
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if header.trim().is_empty() {
                        break;
                    }
                    if let Some(value) = header.to_lowercase().strip_prefix("content-length:") {
                        size = value.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; size];
                reader.read_exact(&mut body).unwrap();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .unwrap();
                (request.trim_end().to_owned(), String::from_utf8(body).unwrap())
            };
            replies.into_iter().map(answer).collect()
        });
        (api, server)
    }

    #[test]
    fn agrega_quita_y_repone() {
        let (api, server) = serve(vec![
            r#"{"next":"x","items":[{"item":{"uri":"a"}},{"item":null}]}"#,
            r#"{"next":null,"items":[{"item":{"uri":"b"}}]}"#,
            "{}",
            "{}",
            "{}",
        ]);
        let nuevo = ["nuevo".to_owned()];
        assert!(api.add_to_playlist("P", &nuevo).unwrap() == 1);
        api.remove_from_playlist("P", &nuevo).unwrap();
        api.insert_in_playlist("P", &nuevo, Some(4)).unwrap();
        let seen = server.join().unwrap();
        assert!(seen[1].0.contains("offset=2"), "{}", seen[1].0);
        let sent = |i: usize| (seen[i].0.as_str(), serde_json::from_str::<Value>(&seen[i].1).unwrap());
        assert_eq!(sent(2), ("POST /playlists/P/items HTTP/1.1", json!({ "uris": ["nuevo"] })));
        assert_eq!(sent(3), ("DELETE /playlists/P/items HTTP/1.1", json!({ "items": [{ "uri": "nuevo" }] })));
        assert_eq!(sent(4), ("POST /playlists/P/items HTTP/1.1", json!({ "uris": ["nuevo"], "position": 4 })));
    }

    #[test]
    fn crea_playlists_privadas_y_editables() {
        let (api, server) = serve(vec![r#"{"uri":"spotify:playlist:7","name":"Nueva","images":null,"owner":{"id":"yo"}}"#,
            r#"{"id":"8","name":"Sin URI"}"#]);
        let created = api.create_playlist("Nueva").unwrap();
        assert_eq!(api.create_playlist("Sin URI").unwrap().uri, "spotify:playlist:8");
        assert!(created.editable && created.kind == Kind::Playlist);
        assert_eq!((created.id(), created.title.as_str()), ("7", "Nueva"));
        let seen = server.join().unwrap();
        assert_eq!(seen[0].0, "POST /me/playlists HTTP/1.1");
        assert_eq!(serde_json::from_str::<Value>(&seen[0].1).unwrap(), json!({ "name": "Nueva", "public": false }));
    }

    #[test]
    fn no_duplica_un_tema_que_ya_estaba() {
        let (api, server) = serve(vec![r#"{"next":null,"items":[{"item":{"uri":"a"}}]}"#]);
        assert_eq!(api.add_to_playlist("P", &["a".to_owned()]).unwrap(), 0);
        assert_eq!(server.join().unwrap().len(), 1);
    }

    #[test]
    fn agrega_varios_de_a_cien_y_sin_repetir() {
        let (api, server) = serve(vec![r#"{"next":null,"items":[{"item":{"uri":"0"}}]}"#, "{}", "{}"]);
        let uris: Vec<String> = (0..151).chain([7]).map(|n| n.to_string()).collect();
        assert_eq!(api.add_to_playlist("P", &uris).unwrap(), 150);
        let seen = server.join().unwrap();
        let sent = |i: usize| serde_json::from_str::<Value>(&seen[i].1).unwrap()["uris"].as_array().unwrap().clone();
        assert_eq!((sent(1).len(), sent(2).len()), (100, 50));
        assert_eq!((&sent(1)[0], &sent(2)[49]), (&json!("1"), &json!("150")));
    }

    #[test]
    fn solo_se_editan_playlists_propias_o_colaborativas() {
        let editable = |owner: &str, collaborative: bool| {
            let raw = json!({ "uri": "spotify:playlist:1", "owner": { "id": owner }, "collaborative": collaborative });
            serde_json::from_value::<Playlist>(raw).unwrap().library_item("yo").editable
        };
        assert!(editable("yo", false) && editable("otro", true));
        assert!(!editable("otro", false));
    }

    #[test]
    fn el_aleatorio_recorre_toda_la_lista() {
        const PAGE: &str = r#"{"total":6,"next":"x","items":[{"track":{"uri":"a"}},{"track":{"uri":"b"}}]}"#;
        // Corta: se baja entera, una vez cada página.
        let (api, server) = serve(vec![PAGE; 3]);
        assert_eq!(api.sample(&View::Liked).unwrap().len(), 6);
        let seen = server.join().unwrap();
        assert!(seen[1].0.contains("offset=2 ") && seen[2].0.contains("offset=4 "));

        // Larga: se sortean páginas distintas y nunca más allá del final.
        const LONG: &str = r#"{"total":2000,"next":"x","items":[{"track":{"uri":"a"}},{"track":{"uri":"b"}}]}"#;
        let (api, server) = serve(vec![LONG; SAMPLE_PAGES + 1]);
        let items = api.sample(&View::Liked).unwrap();
        // Si salió sorteada la primera página, sobra una respuesta: se consume para cerrar el servidor.
        let _ = api.fetch(&View::Liked, 0);
        assert_eq!(items.len(), SAMPLE_PAGES * 2);
        let mut offsets: Vec<u32> = (server.join().unwrap().iter().skip(1))
            .map(|(line, _)| line.split("offset=").nth(1).unwrap().split(' ').next().unwrap().parse().unwrap())
            .collect();
        assert!(offsets.iter().all(|offset| offset % 2 == 0 && *offset < 2000));
        offsets.sort_unstable();
        offsets.dedup();
        assert_eq!(offsets.len(), SAMPLE_PAGES);
    }

    #[test]
    fn enlaza_artistas_y_album_salvo_en_podcasts_y_archivos_locales() {
        let item = |raw: Value| serde_json::from_value::<Track>(raw).unwrap().item(0);
        let song = item(json!({ "uri": "spotify:track:1", "artists": [
            { "name": "A", "uri": "spotify:artist:1" }, { "name": "B", "uri": null }],
            "album": { "uri": "spotify:album:9", "name": "D" } }));
        assert_eq!(song.artists, [Link { name: "A".into(), uri: "spotify:artist:1".into() }]);
        assert_eq!((song.subtitle.as_str(), song.album_uri.as_str()), ("A, B", "spotify:album:9"));
        let local = item(json!({ "uri": "spotify:local:x", "artists": [{ "name": "A", "uri": null }],
            "album": { "uri": null, "name": "D" } }));
        assert!(local.artists.is_empty() && local.album_uri.is_empty());
        let episode = item(json!({ "uri": "spotify:episode:1", "show": { "uri": "spotify:show:1", "name": "P" } }));
        assert_eq!((episode.album.as_str(), episode.album_uri.as_str()), ("P", ""));
    }

    #[test]
    fn busqueda_tolera_nulos() {
        let section = json!({ "total": 2, "next": null, "items": [null, { "uri": "spotify:playlist:9", "name": "P",
            "images": null, "owner": { "display_name": null } }] });
        let page = search_page(section, Kind::Playlist, 0).unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.next, None);
        assert_eq!(encode("ñ a:b"), "%C3%B1%20a%3Ab");
    }
}
