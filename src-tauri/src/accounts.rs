//! Optional store accounts: what never reaches the disk, like games owned but not
//! installed and playtime from other devices.
//!
//! Steam: the player signs in on Steam's own page in a Mantel window (email Steam Guard
//! works, no API key, no mobile authenticator). The session lives in the WebView's own
//! cookie jar. When Mantel needs data, a hidden store page makes the same service calls the
//! store's own pages make (`/um/<Service>/<Method>`, protobuf, signed in by its cookies) and
//! hands each answer over by navigating to a bridge URL that Mantel intercepts. Steam stopped
//! giving pages a Web API token in late 2026, so there is no token to keep. Reading cookies
//! directly is avoided on purpose: on Windows it runs a nested message loop on the UI thread,
//! which froze the sign-in window.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::webview::PageLoadEvent;
use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};
use tokio::sync::{mpsc, Mutex, MutexGuard};

use crate::library::steam_cdn_art;
use crate::model::{now, Achievement, Achievements, Game, Launch};
use crate::protobuf::{fields, Writer};
use crate::store::AppState;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnedSteam {
    pub appid: u32,
    pub name: String,
    pub minutes: u64,
    pub last_played: i64,
    #[serde(default)]
    pub achievements: Option<Achievements>,
}

const STORE: &str = "https://store.steampowered.com";
const LOGIN_WINDOW: &str = "steam-login";
const API_WINDOW: &str = "steam-api";
const BRIDGE_HOST: &str = "mantel.invalid";
/// Runs on a store page once it's loaded: who is signed in, if anyone.
const WHO: &str = "const u=JSON.parse(document.getElementById('application_config')?.dataset.userinfo||'{}');\
    location.replace('https://mantel.invalid/steam#'+(u.logged_in&&u.steamid?'ready:'+u.steamid:'out'))";
/// One hidden store page at a time: they share a window label and Steam's patience.
static API: Mutex<()> = Mutex::const_new(());

enum Outcome {
    /// A store page is open and signed in as this SteamID.
    Ready(u64),
    SignedOut,
    Closed,
    /// Steam answered with an HTTP error (0: no answer at all).
    Failed(u16),
    /// The answer to a service call, by call number.
    Reply(u32, Result<Vec<u8>, String>),
}

/// Runs first on every Steam page: a server error (Steam's maintenance, an outage) is reloaded
/// once after a pause, then handed to Mantel as `!<status>` rather than left on screen.
fn guarded(then: &str) -> String {
    format!(
        "(()=>{{const s=performance.getEntriesByType('navigation')[0]?.responseStatus||0;\
        if(s>=500){{if(!sessionStorage.mantelRetry){{sessionStorage.mantelRetry=1;setTimeout(()=>location.reload(),3000)}}\
        else location.replace('https://{BRIDGE_HOST}/steam#!'+s);return}}\
        sessionStorage.removeItem('mantelRetry');{then}}})()"
    )
}

/// Calls a Steam service from the store page, the way the store does, and passes the answer on
/// as `ok:<n>:<base64>` or `err:<n>:<status>:<eresult>`. Reads are GETs; a method that wants a
/// POST says so with a 405 and gets one, with the raw message as its body.
fn call_js(n: u32, method: &str, input: &[u8]) -> String {
    let b64 = base64::engine::general_purpose::STANDARD.encode(input);
    format!(
        "(()=>{{const u='/um/{method}/',i='{b64}';\
        const send=m=>m==='GET'?fetch(u+'?input_protobuf_encoded='+encodeURIComponent(i),{{credentials:'include'}})\
        :fetch(u,{{method:'POST',credentials:'include',headers:{{'content-type':'application/octet-stream'}},body:Uint8Array.from(atob(i),c=>c.charCodeAt(0))}});\
        send('GET').then(r=>r.status===405?send('POST'):r).then(async r=>{{const e=r.headers.get('x-eresult');\
        if(!r.ok||(e&&e!=='1')||!(r.headers.get('content-type')||'').includes('octet'))return 'err:{n}:'+r.status+':'+(e||'');\
        const b=new Uint8Array(await r.arrayBuffer());let s='';for(let k=0;k<b.length;k+=8192)s+=String.fromCharCode.apply(null,b.subarray(k,k+8192));\
        return 'ok:{n}:'+btoa(s)}}).catch(()=>'err:{n}:0:').then(t=>location.replace('https://{BRIDGE_HOST}/steam#'+t))}})()"
    )
}

/// What the bridge URL's fragment carries.
fn bridge_outcome(fragment: Option<&str>) -> Outcome {
    let body = fragment.map(|f| percent_encoding::percent_decode_str(f).decode_utf8_lossy().to_string()).unwrap_or_default();
    if let Some(status) = body.strip_prefix('!') {
        return Outcome::Failed(status.parse().unwrap_or(0));
    }
    if let Some(id) = body.strip_prefix("ready:") {
        return id.parse().map(Outcome::Ready).unwrap_or(Outcome::SignedOut);
    }
    if let Some(rest) = body.strip_prefix("ok:") {
        let (n, data) = rest.split_once(':').unwrap_or((rest, ""));
        let bytes = base64::engine::general_purpose::STANDARD.decode(data).map_err(|_| "Unexpected answer from Steam".to_string());
        return Outcome::Reply(n.parse().unwrap_or(0), bytes);
    }
    if let Some(rest) = body.strip_prefix("err:") {
        let mut parts = rest.split(':');
        let n = parts.next().and_then(|n| n.parse().ok()).unwrap_or(0);
        let status = parts.next().unwrap_or("0");
        let eresult = parts.next().filter(|e| !e.is_empty());
        let error = match (status, eresult) {
            ("0", _) => "Couldn't reach Steam".to_string(),
            (_, Some(e)) => format!("Steam answered with an error: EResult {e}"),
            (s, None) => format!("Steam answered with an error: {s}"),
        };
        return Outcome::Reply(n, Err(error));
    }
    Outcome::SignedOut
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("Mantel/0.1 (game launcher)")
        .build()
        .unwrap_or_default()
}

/// A window on the Steam store that reports back through `tx`.
fn steam_window(app: &AppHandle, label: &str, url: &str, visible: bool, tx: mpsc::UnboundedSender<Outcome>) -> Result<WebviewWindow, String> {
    let url = Url::parse(url).map_err(|e| e.to_string())?;
    let mut builder = WebviewWindowBuilder::new(app, label, WebviewUrl::External(url));
    // Same WebView2 options as the main window: environments with different flags can't coexist.
    if let Some(args) = app.config().app.windows.first().and_then(|w| w.additional_browser_args.clone()) {
        builder = builder.additional_browser_args(&args);
    }
    let tx_load = tx.clone();
    let tx_nav = tx.clone();
    let w = builder
        .title("Sign in to Steam")
        .inner_size(980.0, 760.0)
        .center()
        .always_on_top(true)
        .visible(visible)
        .on_page_load(move |w, p| {
            if p.event() != PageLoadEvent::Finished {
                return;
            }
            let host = p.url().host_str().unwrap_or_default();
            if !(host.ends_with("steampowered.com") || host.ends_with("steamcommunity.com")) {
                return;
            }
            let path = p.url().path();
            let on_store = host == "store.steampowered.com";
            let _ = w.eval(guarded(if on_store && path.starts_with("/account") { WHO } else { "" }));
            if on_store && path.starts_with("/login") && !visible {
                // A hidden page landed on the sign-in wall: the session is gone.
                let _ = tx_load.send(Outcome::SignedOut);
            }
        })
        .on_navigation(move |url| {
            if url.host_str() != Some(BRIDGE_HOST) {
                return true;
            }
            let _ = tx_nav.send(bridge_outcome(url.fragment()));
            false
        })
        .build()
        .map_err(|e| e.to_string())?;
    let tx_close = Arc::new(tx);
    w.on_window_event(move |e| {
        if matches!(e, WindowEvent::Destroyed) {
            let _ = tx_close.send(Outcome::Closed);
        }
    });
    Ok(w)
}

/// Waits for a store page to say who is signed in.
async fn ready(rx: &mut mpsc::UnboundedReceiver<Outcome>, limit: Duration, closed: &str) -> Result<u64, String> {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(Outcome::Ready(id))) => return Ok(id),
            Ok(Some(Outcome::Reply(..))) => continue,
            Ok(Some(Outcome::Closed) | None) => return Err(closed.into()),
            Ok(Some(Outcome::Failed(0))) => return Err("Couldn't reach Steam".into()),
            Ok(Some(Outcome::Failed(status))) => return Err(format!("Steam answered with an error: {status}")),
            Ok(Some(Outcome::SignedOut)) => return Err("Steam session expired: sign in again".into()),
            Err(_) => return Err("Steam took too long to answer".into()),
        }
    }
}

fn save_account(app: &AppHandle, steam_id: Option<u64>) {
    let state = app.state::<AppState>();
    let mut user = state.user.lock().unwrap();
    user.accounts.steam_signed_in = steam_id.is_some();
    user.accounts.steam_id = steam_id.unwrap_or_default();
    user.accounts.steam_token.clear();
    state.save_user(&user);
}

/// Puts Mantel back in front, then closes a sign-in window. Closed on its own, the window hands
/// the focus to whatever Windows picks, and a Mantel without focus can stop drawing: the screen
/// then stays on "finish signing in" after the sign-in is done.
fn close_sign_in(app: &AppHandle, label: &str) {
    crate::launcher::to_front(app);
    if let Some(w) = app.get_webview_window(label) {
        let _ = w.close();
    }
}

/// Opens Steam's sign-in page above Mantel and returns once the player is signed in.
pub async fn steam_sign_in(app: &AppHandle) -> Result<(), String> {
    if let Some(w) = app.get_webview_window(LOGIN_WINDOW) {
        let _ = w.set_focus();
        return Err("Steam sign-in is already open".into());
    }
    let (tx, mut rx) = mpsc::unbounded_channel();
    steam_window(app, LOGIN_WINDOW, &format!("{STORE}/login/?redir=account%2F"), true, tx)?;
    let outcome = ready(&mut rx, Duration::from_secs(15 * 60), "Sign-in was closed before it finished").await;
    close_sign_in(app, LOGIN_WINDOW);
    let id = outcome.inspect_err(|e| crate::log::warn(&format!("steam sign-in: {e}")))?;
    save_account(app, Some(id));
    crate::log::info("steam: signed in");
    Ok(())
}

/// A hidden store page, signed in, that makes Steam service calls one at a time.
struct Session<'a> {
    app: &'a AppHandle,
    rx: mpsc::UnboundedReceiver<Outcome>,
    steam_id: u64,
    calls: u32,
    _turn: MutexGuard<'a, ()>,
}

impl<'a> Session<'a> {
    async fn open(app: &'a AppHandle) -> Result<Self, String> {
        if !app.state::<AppState>().user.lock().unwrap().accounts.steam_signed_in {
            return Err("Not signed in to Steam".into());
        }
        let turn = API.lock().await;
        if let Some(w) = app.get_webview_window(API_WINDOW) {
            let _ = w.close();
        }
        let (tx, mut rx) = mpsc::unbounded_channel();
        steam_window(app, API_WINDOW, &format!("{STORE}/account/"), false, tx)?;
        match ready(&mut rx, Duration::from_secs(30), "Steam closed the page").await {
            Ok(steam_id) => Ok(Session { app, rx, steam_id, calls: 0, _turn: turn }),
            Err(e) => {
                if let Some(w) = app.get_webview_window(API_WINDOW) {
                    let _ = w.close();
                }
                if e.contains("expired") {
                    save_account(app, None);
                }
                Err(e)
            }
        }
    }

    async fn call(&mut self, method: &str, input: Writer) -> Result<Vec<u8>, String> {
        let w = self.app.get_webview_window(API_WINDOW).ok_or("Steam closed the page")?;
        self.calls += 1;
        let n = self.calls;
        w.eval(call_js(n, method, &input.bytes())).map_err(|e| e.to_string())?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            match tokio::time::timeout_at(deadline, self.rx.recv()).await {
                Ok(Some(Outcome::Reply(m, answer))) if m == n => return answer,
                Ok(Some(Outcome::Closed) | None) => return Err("Steam closed the page".into()),
                Ok(Some(_)) => continue,
                Err(_) => return Err("Steam took too long to answer".into()),
            }
        }
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        if let Some(w) = self.app.get_webview_window(API_WINDOW) {
            let _ = w.close();
        }
    }
}

/// Every game on the signed-in account, with lifetime playtime across all devices, and
/// achievement progress for the games the player has started when asked for.
pub async fn steam_library(app: &AppHandle, with_achievements: bool) -> Result<Vec<OwnedSteam>, String> {
    let mut s = Session::open(app).await?;
    let request = Writer::default().uint(1, s.steam_id).bool(2, true).bool(3, true);
    let mut owned = decode_owned(&s.call("Player/GetOwnedGames", request).await?);
    if with_achievements {
        if let Err(e) = steam_achievements(&mut s, &mut owned).await {
            crate::log::warn(&format!("steam achievements: {e}"));
        }
    }
    Ok(owned)
}

/// Fills in achievement progress for the games the player has started. Games without
/// achievements come back with a total of 0 and stay empty.
async fn steam_achievements(s: &mut Session<'_>, owned: &mut [OwnedSteam]) -> Result<(), String> {
    let ids: Vec<u32> = owned.iter().filter(|o| o.minutes > 0).map(|o| o.appid).collect();
    let mut progress = HashMap::new();
    let mut failed = None;
    for chunk in ids.chunks(100) {
        let request = chunk.iter().fold(Writer::default().uint(1, s.steam_id), |w, id| w.uint(3, u64::from(*id)));
        match s.call("Player/GetAchievementsProgress", request).await {
            Ok(answer) => progress.extend(decode_progress(&answer)),
            Err(e) => failed = Some(e),
        }
    }
    if let (true, Some(e)) = (progress.is_empty(), failed) {
        return Err(e);
    }
    for o in owned.iter_mut() {
        o.achievements = progress.get(&o.appid).cloned();
    }
    Ok(())
}

/// Every achievement of a Steam game with the player's progress, unlocked ones first: the
/// game's list, and the player's state for each one, matched by their internal key.
pub async fn steam_achievement_list(app: &AppHandle, appid: u32) -> Result<Vec<Achievement>, String> {
    let mut s = Session::open(app).await?;
    let schema = s.call("Player/GetGameAchievements", Writer::default().uint(1, u64::from(appid)).string(2, "english")).await?;
    let mine = Writer::default().uint(1, s.steam_id).uint(2, u64::from(appid));
    let unlocked = decode_unlocked(&s.call("Player/GetUserAchievements", mine).await?);
    let mut list: Vec<Achievement> = decode_schema(&schema).iter().filter_map(|a| steam_achievement(appid, a, &unlocked)).collect();
    list.sort_by_key(|a| !a.unlocked);
    Ok(list)
}

/// `CPlayer_GetOwnedGames_Response`: games (2) with appid (1), name (2), playtime_forever (4)
/// and rtime_last_played (11).
fn decode_owned(buf: &[u8]) -> Vec<OwnedSteam> {
    fields(buf)
        .filter(|(f, _)| *f == 2)
        .filter_map(|(_, game)| {
            let mut g = OwnedSteam { appid: 0, name: String::new(), minutes: 0, last_played: 0, achievements: None };
            for (f, v) in fields(game.bytes()) {
                match f {
                    1 => g.appid = v.uint() as u32,
                    2 => g.name = v.string(),
                    4 => g.minutes = v.uint(),
                    11 => g.last_played = v.uint() as i64,
                    _ => {}
                }
            }
            (g.appid != 0 && !g.name.is_empty()).then_some(g)
        })
        .collect()
}

/// `CPlayer_GetAchievementsProgress_Response`: achievement_progress (1) with appid (1),
/// unlocked (2) and total (3).
fn decode_progress(buf: &[u8]) -> HashMap<u32, Achievements> {
    fields(buf)
        .filter(|(f, _)| *f == 1)
        .filter_map(|(_, p)| {
            let (mut appid, mut unlocked, mut total) = (0, 0, 0);
            for (f, v) in fields(p.bytes()) {
                match f {
                    1 => appid = v.uint() as u32,
                    2 => unlocked = v.uint() as u32,
                    3 => total = v.uint() as u32,
                    _ => {}
                }
            }
            Some((appid, steam_progress(unlocked, total)?))
        })
        .collect()
}

/// One achievement of a game's list.
#[derive(Default)]
struct SteamAchievement {
    key: u32,
    name: String,
    description: String,
    icon: String,
    icon_gray: String,
    hidden: bool,
    percent: Option<f32>,
}

/// `CPlayer_GetGameAchievements_Response`: achievements (1) with localized_name (2),
/// localized_desc (3), icon (4), icon_gray (5), hidden (6), player_percent_unlocked (7) and
/// internal_key (8).
fn decode_schema(buf: &[u8]) -> Vec<SteamAchievement> {
    fields(buf)
        .filter(|(f, _)| *f == 1)
        .map(|(_, a)| {
            let mut x = SteamAchievement::default();
            for (f, v) in fields(a.bytes()) {
                match f {
                    2 => x.name = v.string(),
                    3 => x.description = v.string(),
                    4 => x.icon = v.string(),
                    5 => x.icon_gray = v.string(),
                    6 => x.hidden = v.uint() != 0,
                    7 => x.percent = v.string().parse().ok(),
                    8 => x.key = v.uint() as u32,
                    _ => {}
                }
            }
            x
        })
        .collect()
}

/// `CPlayer_GetUserAchievements_Response`: achievements (1) with internal_key (1), unlocked (2)
/// and unlock_time (3): the unlocked ones by key, with when, when Steam knows.
fn decode_unlocked(buf: &[u8]) -> HashMap<u32, Option<i64>> {
    fields(buf)
        .filter(|(f, _)| *f == 1)
        .filter_map(|(_, a)| {
            let (mut key, mut unlocked, mut at) = (0, false, 0);
            for (f, v) in fields(a.bytes()) {
                match f {
                    1 => key = v.uint() as u32,
                    2 => unlocked = v.uint() != 0,
                    3 => at = v.uint() as i64,
                    _ => {}
                }
            }
            unlocked.then_some((key, (at > 0).then_some(at)))
        })
        .collect()
}

fn steam_achievement(appid: u32, a: &SteamAchievement, unlocked: &HashMap<u32, Option<i64>>) -> Option<Achievement> {
    if a.name.is_empty() {
        return None;
    }
    let got = unlocked.contains_key(&a.key);
    let image = if got || a.icon_gray.is_empty() { &a.icon } else { &a.icon_gray };
    Some(Achievement {
        name: a.name.clone(),
        description: a.description.clone(),
        icon: (!image.is_empty()).then(|| format!("https://cdn.cloudflare.steamstatic.com/steamcommunity/public/images/apps/{appid}/{image}")),
        unlocked: got,
        unlocked_at: unlocked.get(&a.key).copied().flatten(),
        rarity: a.percent,
        gamerscore: None,
        secret: !got && a.hidden,
    })
}

fn steam_progress(unlocked: u32, total: u32) -> Option<Achievements> {
    (total > 0).then(|| Achievements {
        unlocked,
        total,
        percent: (100.0 * unlocked as f64 / total as f64).round() as u8,
        gamerscore: None,
        gamerscore_total: None,
    })
}

/// Forgets the account here and empties the WebView's cookie jar.
pub async fn steam_sign_out(app: &AppHandle) {
    save_account(app, None);
    let _turn = API.lock().await;
    let (tx, _rx) = mpsc::unbounded_channel();
    if let Ok(w) = steam_window(app, API_WINDOW, "about:blank", false, tx) {
        let _ = tauri::async_runtime::spawn_blocking(move || {
            let _ = w.clear_all_browsing_data();
            let _ = w.close();
        })
        .await;
    }
}

// ---- Xbox ---------------------------------------------------------------------------
//
// Microsoft sign-in in a Mantel window, then the usual Xbox Live hops: user token, then an
// XSTS token that the title and stats services accept.

/// Mantel's own app registration (public client, personal Microsoft accounts).
const XBOX_CLIENT_ID: &str = "21eaa04f-e328-4cb4-a047-f0f9175f3690";
/// The same string at every step: Live rejects a token request whose scopes differ in
/// any way from what the player consented to.
const XBOX_SCOPE: &str = "Xboxlive.signin Xboxlive.offline_access";
// The Live endpoints, not login.microsoftonline.com: personal-account app registrations
// count as "first party" there and can't be granted Xbox Live (AADSTS65002).
const LIVE_TOKEN: &str = "https://login.live.com/oauth20_token.srf";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct XboxSession {
    #[serde(with = "crate::store::secret")]
    pub token: String,
    pub uhs: String,
    pub xuid: String,
    pub gamertag: String,
    pub not_after: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct XboxTitle {
    pub pfn: String,
    pub name: String,
    pub minutes: u64,
    pub last_played: i64,
    pub image: Option<String>,
    /// Store id like 9PCR3Z2MSM4T; the Xbox app opens its game page by it.
    #[serde(default)]
    pub product_id: Option<String>,
    #[serde(default)]
    pub achievements: Option<Achievements>,
    /// Xbox Live's numeric title id, which the achievements service goes by.
    #[serde(default)]
    pub title_id: String,
}

const LIVE_AUTHORIZE: &str = "https://login.live.com/oauth20_authorize.srf";
/// Registered as a redirect URI on the app; the sign-in window never actually loads it.
const LIVE_REDIRECT: &str = "https://login.live.com/oauth20_desktop.srf";
const XBOX_WINDOW: &str = "xbox-login";

fn ms_error(v: &Value) -> String {
    v.get("error_description")
        .or_else(|| v.get("error"))
        .and_then(Value::as_str)
        .map(|e| e.lines().next().unwrap_or(e).to_string())
        .unwrap_or_else(|| "Microsoft sign-in failed".into())
}

/// Microsoft's sign-in page in a Mantel window, as Playnite does it. The code arrives on the
/// redirect, which Mantel intercepts. (Sign-in by code at microsoft.com/link can't work:
/// that page is a Microsoft first-party app and can't grant Xbox Live to third parties.)
pub async fn xbox_sign_in(app: &AppHandle) -> Result<String, String> {
    if let Some(w) = app.get_webview_window(XBOX_WINDOW) {
        let _ = w.set_focus();
        return Err("Microsoft sign-in is already open".into());
    }
    let mut url = Url::parse(LIVE_AUTHORIZE).map_err(|e| e.to_string())?;
    url.query_pairs_mut()
        .append_pair("client_id", XBOX_CLIENT_ID)
        .append_pair("response_type", "code")
        .append_pair("scope", XBOX_SCOPE)
        .append_pair("redirect_uri", LIVE_REDIRECT)
        .append_pair("prompt", "select_account");

    let (tx, mut rx) = mpsc::unbounded_channel::<Result<String, String>>();
    let tx_nav = tx.clone();
    let mut builder = WebviewWindowBuilder::new(app, XBOX_WINDOW, WebviewUrl::External(url));
    if let Some(args) = app.config().app.windows.first().and_then(|w| w.additional_browser_args.clone()) {
        builder = builder.additional_browser_args(&args);
    }
    // Host and path only: the query carries the code.
    let page = |u: &Url| format!("{}{}", u.host_str().unwrap_or_default(), u.path());
    crate::log::info("xbox sign-in: opened");
    let w = builder
        .title("Sign in to Xbox")
        .inner_size(980.0, 760.0)
        .center()
        .always_on_top(true)
        .on_page_load(move |_, p| {
            if p.event() == PageLoadEvent::Finished {
                crate::log::info(&format!("xbox sign-in: showing {}", page(p.url())));
            }
        })
        .on_navigation(move |u| {
            if !u.as_str().starts_with(LIVE_REDIRECT) {
                crate::log::info(&format!("xbox sign-in: going to {}", page(u)));
                return true;
            }
            crate::log::info("xbox sign-in: Microsoft answered");
            let get = |k: &str| u.query_pairs().find(|(key, _)| key == k).map(|(_, v)| v.to_string());
            let _ = tx_nav.send(match (get("code"), get("error_description").or_else(|| get("error"))) {
                (Some(code), _) => Ok(code),
                (None, Some(e)) => Err(e),
                (None, None) => Err("Microsoft sign-in failed".into()),
            });
            false
        })
        .build()
        .map_err(|e| e.to_string())?;
    let tx_close = Arc::new(tx);
    w.on_window_event(move |e| {
        if matches!(e, WindowEvent::Destroyed) {
            crate::log::info("xbox sign-in: window closed");
            let _ = tx_close.send(Err("Sign-in was closed before it finished".into()));
        }
    });

    let outcome = tokio::time::timeout(Duration::from_secs(15 * 60), rx.recv()).await;
    close_sign_in(app, XBOX_WINDOW);
    let code = match outcome {
        Ok(Some(r)) => r?,
        _ => return Err("Microsoft sign-in timed out".into()),
    };

    let v: Value = client()
        .post(LIVE_TOKEN)
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", XBOX_CLIENT_ID),
            ("code", &code),
            ("redirect_uri", LIVE_REDIRECT),
            ("scope", XBOX_SCOPE),
        ])
        .send()
        .await
        .map_err(|e| format!("Couldn't reach Microsoft: {e}"))?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    let access = v.get("access_token").and_then(Value::as_str).ok_or_else(|| ms_error(&v))?;
    let refresh = v.get("refresh_token").and_then(Value::as_str).unwrap_or_default().to_string();
    let session = xbox_live(access).await?;
    save_xbox(app, &refresh, &session);
    crate::log::info("xbox: signed in");
    Ok(session.gamertag)
}

/// Microsoft access token → Xbox Live user token → XSTS token for xboxlive.com.
async fn xbox_live(access_token: &str) -> Result<XboxSession, String> {
    let http = client();
    let user: Value = http
        .post("https://user.auth.xboxlive.com/user/authenticate")
        .header("x-xbl-contract-version", "1")
        .json(&serde_json::json!({
            "Properties": { "AuthMethod": "RPS", "SiteName": "user.auth.xboxlive.com", "RpsTicket": format!("d={access_token}") },
            "RelyingParty": "http://auth.xboxlive.com",
            "TokenType": "JWT",
        }))
        .send()
        .await
        .map_err(|e| format!("Couldn't reach Xbox Live: {e}"))?
        .json()
        .await
        .map_err(|_| "Xbox Live refused the Microsoft sign-in".to_string())?;
    let user_token = user.get("Token").and_then(Value::as_str).ok_or("Xbox Live refused the Microsoft sign-in")?;

    let res = http
        .post("https://xsts.auth.xboxlive.com/xsts/authorize")
        .header("x-xbl-contract-version", "1")
        .json(&serde_json::json!({
            "Properties": { "SandboxId": "RETAIL", "UserTokens": [user_token] },
            "RelyingParty": "http://xboxlive.com",
            "TokenType": "JWT",
        }))
        .send()
        .await
        .map_err(|e| format!("Couldn't reach Xbox Live: {e}"))?;
    if res.status().as_u16() == 401 {
        // XErr codes: no Xbox profile yet, child account, region…
        let body: Value = res.json().await.unwrap_or_default();
        return Err(match body.get("XErr").and_then(Value::as_u64) {
            Some(2148916233) => "This Microsoft account has no Xbox profile yet. Create one at xbox.com first.".into(),
            Some(2148916238) => "Child accounts need a parent's permission for Xbox Live.".into(),
            _ => "Xbox Live refused the sign-in".into(),
        });
    }
    let xsts: Value = res.json().await.map_err(|e| e.to_string())?;
    let claims = xsts.pointer("/DisplayClaims/xui/0").ok_or("Xbox Live sent no profile")?;
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    Ok(XboxSession {
        token: s(&xsts, "Token"),
        uhs: s(claims, "uhs"),
        xuid: s(claims, "xid"),
        gamertag: s(claims, "gtg"),
        not_after: parse_iso(&s(&xsts, "NotAfter")).unwrap_or_else(|| now() + 3600),
    })
}

fn save_xbox(app: &AppHandle, refresh: &str, session: &XboxSession) {
    let state = app.state::<AppState>();
    let mut user = state.user.lock().unwrap();
    if !refresh.is_empty() {
        user.accounts.xbox_refresh = refresh.to_string();
    }
    user.accounts.xbox_gamertag = session.gamertag.clone();
    user.accounts.xbox_session = session.clone();
    state.save_user(&user);
}

/// A live XSTS session, refreshed through the Microsoft refresh token when it expires.
async fn xbox_session(app: &AppHandle) -> Result<XboxSession, String> {
    let (refresh, session) = {
        let state = app.state::<AppState>();
        let user = state.user.lock().unwrap();
        (user.accounts.xbox_refresh.clone(), user.accounts.xbox_session.clone())
    };
    if refresh.is_empty() {
        return Err("Not signed in to Xbox".into());
    }
    if session.not_after > now() + 300 && !session.token.is_empty() {
        return Ok(session);
    }
    let v: Value = client()
        .post(LIVE_TOKEN)
        .form(&[("grant_type", "refresh_token"), ("client_id", XBOX_CLIENT_ID), ("refresh_token", &refresh), ("scope", XBOX_SCOPE)])
        .send()
        .await
        .map_err(|e| format!("Couldn't reach Microsoft: {e}"))?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    let access = v.get("access_token").and_then(Value::as_str).ok_or_else(|| format!("Xbox sign-in expired: {}", ms_error(&v)))?;
    let next_refresh = v.get("refresh_token").and_then(Value::as_str).unwrap_or(&refresh).to_string();
    let session = xbox_live(access).await?;
    save_xbox(app, &next_refresh, &session);
    crate::log::info("xbox: session refreshed");
    Ok(session)
}

/// PC games on the account with last-played times and minutes played.
pub async fn xbox_titles(app: &AppHandle) -> Result<Vec<XboxTitle>, String> {
    let session = xbox_session(app).await?;
    let auth = format!("XBL3.0 x={};{}", session.uhs, session.token);
    let http = client();
    let history: Value = http
        .get(format!("https://titlehub.xboxlive.com/users/xuid({})/titles/titlehistory/decoration/detail,image,achievement", session.xuid))
        .header("Authorization", &auth)
        .header("x-xbl-contract-version", "2")
        .header("Accept-Language", "en-US")
        .send()
        .await
        .map_err(|e| format!("Couldn't reach Xbox Live: {e}"))?
        .json()
        .await
        .map_err(|e| format!("Unexpected answer from Xbox Live: {e}"))?;
    let titles: Vec<&Value> = history
        .get("titles")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|t| t.get("type").and_then(Value::as_str) == Some("Game"))
                .filter(|t| t.get("pfn").and_then(Value::as_str).is_some_and(|p| !p.is_empty()))
                .filter(|t| t.get("devices").and_then(Value::as_array).is_some_and(|d| d.iter().any(|x| x.as_str() == Some("PC"))))
                .collect()
        })
        .unwrap_or_default();

    let ids: Vec<&str> = titles.iter().filter_map(|t| t.get("titleId").and_then(Value::as_str)).collect();
    let minutes = if ids.is_empty() { Default::default() } else { xbox_minutes(&http, &auth, &session.xuid, &ids).await };

    Ok(titles
        .iter()
        .filter_map(|t| {
            let id = t.get("titleId").and_then(Value::as_str).unwrap_or_default();
            Some(XboxTitle {
                pfn: t.get("pfn")?.as_str()?.to_string(),
                name: t.get("name")?.as_str()?.replace("(PC)", "").trim().to_string(),
                minutes: minutes.get(id).copied().unwrap_or(0),
                last_played: t.pointer("/titleHistory/lastTimePlayed").and_then(Value::as_str).and_then(parse_iso).unwrap_or(0),
                image: t.get("displayImage").and_then(Value::as_str).map(String::from),
                product_id: t
                    .pointer("/detail/availabilities")
                    .and_then(Value::as_array)
                    .and_then(|a| a.iter().find_map(|x| x.get("ProductId")?.as_str().filter(|p| !p.is_empty())))
                    .map(String::from),
                achievements: t.get("achievement").and_then(xbox_achievements),
                title_id: id.to_string(),
            })
        })
        .collect())
}

/// Titlehub's `achievement` decoration. Newer titles often report no achievement total,
/// only gamerscore, so the percentage comes from Xbox Live itself.
fn xbox_achievements(a: &Value) -> Option<Achievements> {
    let n = |k: &str| a.get(k).and_then(Value::as_u64).unwrap_or(0) as u32;
    let (unlocked, total, score, score_total) = (n("currentAchievements"), n("totalAchievements"), n("currentGamerscore"), n("totalGamerscore"));
    if total == 0 && score_total == 0 {
        return None;
    }
    let percent = a.get("progressPercentage").and_then(Value::as_f64).unwrap_or_else(|| {
        if score_total > 0 { 100.0 * score as f64 / score_total as f64 } else { 100.0 * unlocked as f64 / total as f64 }
    });
    Some(Achievements {
        unlocked,
        total,
        percent: percent.round().clamp(0.0, 100.0) as u8,
        gamerscore: (score_total > 0).then_some(score),
        gamerscore_total: (score_total > 0).then_some(score_total),
    })
}

/// Titlehub leaves the achievement count out for most newer titles. Counts learned before
/// carry over, and installed games, the ones Home shows, get theirs from their list.
pub async fn xbox_counts(app: &AppHandle, titles: &mut [XboxTitle], known: &[XboxTitle], installed: &[String]) {
    for t in titles.iter_mut() {
        let Some(a) = t.achievements.as_mut().filter(|a| a.total == 0) else { continue };
        let total = known.iter().find(|k| k.title_id == t.title_id).and_then(|k| k.achievements.as_ref()).map(|k| k.total);
        if let Some(total) = total.filter(|&n| n > 0) {
            a.count(a.unlocked, total);
        }
    }
    let todo: Vec<String> = titles
        .iter()
        .filter(|t| installed.iter().any(|pfn| pfn.eq_ignore_ascii_case(&t.pfn)) && t.achievements.as_ref().is_some_and(|a| a.total == 0))
        .map(|t| t.title_id.clone())
        .collect();
    let lists = futures::future::join_all(todo.iter().map(|id| xbox_achievement_list(app, id))).await;
    for (id, list) in todo.iter().zip(lists) {
        match list {
            Ok(list) if !list.is_empty() => {
                if let Some(a) = titles.iter_mut().find(|t| &t.title_id == id).and_then(|t| t.achievements.as_mut()) {
                    a.count(list.iter().filter(|x| x.unlocked).count() as u32, list.len() as u32);
                }
            }
            Ok(_) => {}
            Err(e) => crate::log::warn(&format!("xbox achievements for {id}: {e}")),
        }
    }
}

/// Every achievement of an Xbox title with the player's progress, unlocked ones first.
pub async fn xbox_achievement_list(app: &AppHandle, title_id: &str) -> Result<Vec<Achievement>, String> {
    let session = xbox_session(app).await?;
    let v: Value = client()
        .get(format!("https://achievements.xboxlive.com/users/xuid({})/achievements", session.xuid))
        .query(&[("titleId", title_id), ("maxItems", "1000")])
        .header("Authorization", format!("XBL3.0 x={};{}", session.uhs, session.token))
        .header("x-xbl-contract-version", "2")
        .header("Accept-Language", "en-US")
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| format!("Couldn't get achievements from Xbox Live: {e}"))?
        .json()
        .await
        .map_err(|e| format!("Unexpected answer from Xbox Live: {e}"))?;
    let mut list: Vec<Achievement> = v.get("achievements").and_then(Value::as_array).map(|a| a.iter().filter_map(xbox_achievement).collect()).unwrap_or_default();
    list.sort_by_key(|a| (!a.unlocked, -a.unlocked_at.unwrap_or(0)));
    Ok(list)
}

fn xbox_achievement(a: &Value) -> Option<Achievement> {
    let unlocked = a.get("progressState")?.as_str()? == "Achieved";
    let text = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    Some(Achievement {
        name: a.get("name")?.as_str()?.to_string(),
        description: text(if unlocked { "description" } else { "lockedDescription" }),
        icon: a
            .get("mediaAssets")
            .and_then(Value::as_array)
            .and_then(|m| m.iter().find(|x| x.get("type").and_then(Value::as_str) == Some("Icon")))
            .and_then(|x| x.get("url")?.as_str())
            .map(String::from),
        unlocked,
        // Locked ones carry year 1 here.
        unlocked_at: a.pointer("/progression/timeUnlocked").and_then(Value::as_str).and_then(parse_iso).filter(|&t| unlocked && t > 0),
        rarity: a.pointer("/rarity/currentPercentage").and_then(Value::as_f64).map(|r| r as f32),
        gamerscore: a
            .get("rewards")
            .and_then(Value::as_array)
            .and_then(|r| r.iter().find(|x| x.get("type").and_then(Value::as_str) == Some("Gamerscore")))
            .and_then(|x| x.get("value")?.as_str()?.parse().ok()),
        secret: !unlocked && a.get("isSecret").and_then(Value::as_bool).unwrap_or(false),
    })
}

/// Minutes played per title id. Xbox Live answers slower the more titles one request names
/// (246 took 17 s, past the client's timeout), so they go in batches, all at once.
async fn xbox_minutes(http: &reqwest::Client, auth: &str, xuid: &str, ids: &[&str]) -> std::collections::HashMap<String, u64> {
    let batches = ids.chunks(50).map(|chunk| xbox_minutes_batch(http, auth, xuid, chunk));
    let mut minutes = std::collections::HashMap::new();
    for batch in futures::future::join_all(batches).await {
        match batch {
            Ok(found) => minutes.extend(found),
            Err(e) => crate::log::warn(&format!("xbox playtime: {e}")),
        }
    }
    minutes
}

async fn xbox_minutes_batch(http: &reqwest::Client, auth: &str, xuid: &str, ids: &[&str]) -> Result<Vec<(String, u64)>, String> {
    let body = serde_json::json!({
        "arrangebyfield": "xuid",
        "xuids": [xuid],
        "stats": ids.iter().map(|id| serde_json::json!({ "name": "MinutesPlayed", "titleid": id })).collect::<Vec<_>>(),
    });
    let v: Value = http
        .post("https://userstats.xboxlive.com/batch")
        .header("Authorization", auth)
        .header("x-xbl-contract-version", "2")
        .json(&body)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    Ok(v.pointer("/statlistscollection/0/stats")
        .and_then(Value::as_array)
        .map(|stats| {
            stats
                .iter()
                .filter_map(|s| {
                    let id = s.get("titleid")?.as_str()?.to_string();
                    let value = s.get("value")?.as_str()?.parse().ok()?;
                    Some((id, value))
                })
                .collect()
        })
        .unwrap_or_default())
}

/// Title history links its art over plain http, which the page's content policy refuses, and at
/// full size, a megabyte or more per cover.
fn cover_url(image: &str) -> String {
    let url = image.strip_prefix("http://").map_or_else(|| image.to_string(), |rest| format!("https://{rest}"));
    if url.contains("store-images.") && !url.contains('?') {
        format!("{url}?w=600")
    } else {
        url
    }
}

/// Installed games gain account playtime; the rest open their page in the Xbox app to
/// install, or the Microsoft Store when Live sent no store id.
pub fn merge_xbox(games: &mut Vec<Game>, titles: &[XboxTitle]) {
    for t in titles {
        let last = (t.last_played > 0).then_some(t.last_played);
        if let Some(g) = games.iter_mut().find(|g| g.source == "xbox" && g.source_id.eq_ignore_ascii_case(&t.pfn)) {
            g.playtime_minutes = g.playtime_minutes.max(t.minutes);
            g.last_played = g.last_played.max(last);
            g.achievements = t.achievements.clone();
            continue;
        }
        let uri = match &t.product_id {
            Some(id) => format!("msxbox://game/?productId={id}"),
            None => format!("ms-windows-store://pdp/?PFN={}", t.pfn),
        };
        let mut g = Game::new("xbox", t.pfn.clone(), t.name.clone(), Launch::Uri { uri });
        g.installed = false;
        g.playtime_minutes = t.minutes;
        g.last_played = last;
        g.art.cover.extend(t.image.as_deref().map(cover_url));
        g.achievements = t.achievements.clone();
        games.push(g);
    }
}

/// `2026-10-28T12:34:56.1234567Z` → unix seconds (UTC only, which is all Xbox Live sends).
fn parse_iso(s: &str) -> Option<i64> {
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-').map(|x| x.parse::<i64>());
    let (y, m, day) = (d.next()?.ok()?, d.next()?.ok()?, d.next()?.ok()?);
    let mut t = time.trim_end_matches('Z').split(':');
    let (h, min) = (t.next()?.parse::<i64>().ok()?, t.next()?.parse::<i64>().ok()?);
    let sec = t.next().and_then(|x| x.split('.').next()?.parse::<i64>().ok()).unwrap_or(0);
    // Days from civil (Howard Hinnant).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146097 + doe - 719468) * 86400 + h * 3600 + min * 60 + sec)
}

/// Steam came out in 2003. For games last played before it kept track it answers with a date
/// next to 1970, which only means it doesn't know.
const STEAM_BEGAN: i64 = 1_063_000_000;

/// Folds account data into a scan: better playtime for installed games, and entries
/// for the rest that open Steam's install dialog.
pub fn merge_steam(games: &mut Vec<Game>, owned: &[OwnedSteam]) {
    for o in owned {
        let id = format!("steam:{}", o.appid);
        let last = (o.last_played > STEAM_BEGAN).then_some(o.last_played);
        if let Some(g) = games.iter_mut().find(|g| g.id == id) {
            g.playtime_minutes = g.playtime_minutes.max(o.minutes);
            g.last_played = g.last_played.max(last);
            g.achievements = o.achievements.clone();
            continue;
        }
        let mut g = Game::new("steam", o.appid.to_string(), o.name.clone(), Launch::Uri { uri: format!("steam://install/{}", o.appid) });
        g.installed = false;
        g.steam_app_id = Some(o.appid);
        g.art = steam_cdn_art(o.appid);
        g.playtime_minutes = o.minutes;
        g.last_played = last;
        g.achievements = o.achievements.clone();
        games.push(g);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_for_covers_over_https_at_their_size() {
        assert_eq!(cover_url("http://store-images.s-microsoft.com/image/apps.1.2"), "https://store-images.s-microsoft.com/image/apps.1.2?w=600");
        assert_eq!(cover_url("https://store-images.microsoft.com/image/apps.1.2"), "https://store-images.microsoft.com/image/apps.1.2?w=600");
        assert_eq!(cover_url("http://images-eds.xboxlive.com/image?url=abc"), "https://images-eds.xboxlive.com/image?url=abc");
    }

    #[test]
    fn takes_steams_dates_near_1970_as_unknown() {
        let owned = |last_played| OwnedSteam { appid: 400, name: "Portal".into(), minutes: 22, last_played, achievements: None };
        let mut games = Vec::new();
        merge_steam(&mut games, &[owned(86400)]);
        assert_eq!(games[0].last_played, None);
        let mut games = Vec::new();
        merge_steam(&mut games, &[owned(1_700_000_000)]);
        assert_eq!(games[0].last_played, Some(1_700_000_000));
    }

    #[test]
    fn checks_the_page_before_asking_who_is_signed_in() {
        let js = guarded(WHO);
        assert!(js.starts_with("(()=>{") && js.ends_with("})()"));
        assert!(js.contains("https://mantel.invalid/steam#!'+s"));
        assert!(js.find("responseStatus").unwrap() < js.find("userinfo").unwrap());
    }

    #[test]
    fn reads_the_bridge() {
        assert!(matches!(bridge_outcome(Some("!500")), Outcome::Failed(500)));
        assert!(matches!(bridge_outcome(Some("!0")), Outcome::Failed(0)));
        assert!(matches!(bridge_outcome(Some("ready:76561198000000000")), Outcome::Ready(76561198000000000)));
        assert!(matches!(bridge_outcome(Some("out")), Outcome::SignedOut));
        assert!(matches!(bridge_outcome(None), Outcome::SignedOut));
        assert!(matches!(bridge_outcome(Some("ok:3:CAE%3D")), Outcome::Reply(3, Ok(b)) if b == [8, 1]));
        assert!(matches!(bridge_outcome(Some("err:4:0:")), Outcome::Reply(4, Err(e)) if e == "Couldn't reach Steam"));
        assert!(matches!(bridge_outcome(Some("err:5:200:15")), Outcome::Reply(5, Err(e)) if e.ends_with("EResult 15")));
        assert!(matches!(bridge_outcome(Some("err:6:502:")), Outcome::Reply(6, Err(e)) if e.ends_with(": 502")));
    }

    #[test]
    fn reads_owned_games() {
        let game = |id: u64, name: &str, minutes: u64, last: u64| Writer::default().uint(1, id).string(2, name).uint(3, 1).uint(4, minutes).uint(11, last).bytes();
        let mut msg = Writer::default().uint(1, 2).bytes();
        for g in [game(400, "Portal", 22, 1_700_000_000), game(0, "", 0, 0), game(620, "Portal 2", 0, 0)] {
            msg.extend([2 << 3 | 2, g.len() as u8]);
            msg.extend(g);
        }
        let owned = decode_owned(&msg);
        assert_eq!(owned.len(), 2);
        assert_eq!((owned[0].appid, owned[0].name.as_str(), owned[0].minutes, owned[0].last_played), (400, "Portal", 22, 1_700_000_000));
        assert_eq!(owned[1].appid, 620);
    }

    #[test]
    fn reads_progress_and_unlocked_achievements() {
        let p = Writer::default().uint(1, 730).uint(2, 1).uint(3, 3).bytes();
        let none = Writer::default().uint(1, 1).uint(3, 0).bytes();
        let mut msg = Vec::new();
        for x in [p, none] {
            msg.extend([1 << 3 | 2, x.len() as u8]);
            msg.extend(x);
        }
        let progress = decode_progress(&msg);
        assert_eq!(progress.get(&730).map(|a| (a.unlocked, a.total, a.percent)), Some((1, 3, 33)));
        assert!(!progress.contains_key(&1));

        let mut timed = Writer::default().uint(1, 5).bool(2, true).bytes();
        timed.extend([3 << 3 | 5]);
        timed.extend(86400u32.to_le_bytes());
        let mut msg = Vec::new();
        for a in [Writer::default().uint(1, 3).bool(2, true).bytes(), Writer::default().uint(1, 4).bool(2, false).bytes(), timed] {
            msg.extend([1 << 3 | 2, a.len() as u8]);
            msg.extend(a);
        }
        let unlocked = decode_unlocked(&msg);
        assert_eq!(unlocked, HashMap::from([(3, None), (5, Some(86400))]));
    }

    #[test]
    fn parses_xbox_dates() {
        assert_eq!(parse_iso("1970-01-02T00:00:00Z"), Some(86400));
        assert_eq!(parse_iso("2026-10-28T12:34:56.1234567Z"), Some(1793190896));
    }

    #[test]
    fn reads_xbox_achievements() {
        let a = |v: Value| xbox_achievements(&v);
        let full = a(serde_json::json!({"currentAchievements": 12, "totalAchievements": 50, "currentGamerscore": 230, "totalGamerscore": 1000, "progressPercentage": 23}));
        assert_eq!(full, Some(Achievements { unlocked: 12, total: 50, percent: 23, gamerscore: Some(230), gamerscore_total: Some(1000) }));
        let no_total = a(serde_json::json!({"currentAchievements": 3, "totalAchievements": 0, "currentGamerscore": 45, "totalGamerscore": 1000}));
        assert_eq!(no_total.map(|x| (x.total, x.percent)), Some((0, 5)));
        assert_eq!(a(serde_json::json!({"currentAchievements": 0, "totalAchievements": 0, "currentGamerscore": 0, "totalGamerscore": 0})), None);
    }

    #[test]
    fn reads_steam_progress() {
        let p = steam_progress(1, 3);
        assert_eq!(p.map(|a| (a.unlocked, a.total, a.percent)), Some((1, 3, 33)));
        assert_eq!(steam_progress(0, 0), None);
    }

    #[test]
    fn reads_achievement_lists() {
        let x = xbox_achievement(&serde_json::json!({
            "name": "Emergence Begins", "description": "Unlock during Act 1.", "lockedDescription": "Hidden",
            "isSecret": true, "progressState": "Achieved",
            "progression": {"timeUnlocked": "1970-01-02T00:00:00.0000000Z"},
            "mediaAssets": [{"type": "Icon", "url": "https://img/x"}],
            "rewards": [{"type": "Gamerscore", "value": "15"}], "rarity": null
        }))
        .unwrap();
        assert_eq!((x.unlocked, x.unlocked_at, x.gamerscore, x.secret, x.icon.as_deref()), (true, Some(86400), Some(15), false, Some("https://img/x")));
        let locked = xbox_achievement(&serde_json::json!({
            "name": "Later", "lockedDescription": "Keep going", "isSecret": true, "progressState": "NotStarted",
            "progression": {"timeUnlocked": "0001-01-01T00:00:00.0000000Z"}
        }))
        .unwrap();
        assert_eq!((locked.unlocked, locked.unlocked_at, locked.secret, locked.description.as_str()), (false, None, true, "Keep going"));

        let s = SteamAchievement { key: 9, name: "Timber!!".into(), description: "Chop".into(), icon: "a.jpg".into(), icon_gray: "b.jpg".into(), hidden: false, percent: Some(87.0) };
        let got = steam_achievement(105600, &s, &HashMap::from([(9, Some(86400))])).unwrap();
        assert!(got.unlocked && got.unlocked_at == Some(86400) && got.icon.unwrap().ends_with("/105600/a.jpg"));
        let not = steam_achievement(105600, &s, &HashMap::new()).unwrap();
        assert!(!not.unlocked && not.icon.unwrap().ends_with("/b.jpg") && not.rarity == Some(87.0));
    }
}
