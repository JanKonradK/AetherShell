//! Now Playing via `GlobalSystemMediaTransportControlsSessionManager` (SMTC).
//!
//! One dedicated MTA worker owns the session manager, subscribes to current-session,
//! media-properties and playback-info events, and publishes `Option<NowPlaying>`. Album art is
//! decoded by WIC into [`ART_PX`]x[`ART_PX`] premultiplied BGRA (`NowPlaying::art`), and skipped
//! while a game has focus ([`set_game_focus`]). Transport commands go to the current session, with
//! media keys (`SendInput`) as the fallback when no session exists.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use aether_types::{media_caps, MediaCmd, NowPlaying, PlaybackStatus};
use windows::Foundation::TypedEventHandler;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as WinStatus,
};
use windows::Storage::Streams::{DataReader, IRandomAccessStreamReference};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnLoad, WICRect,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};

/// Edge of the decoded album art square.
pub const ART_PX: u32 = 64;
/// Encoded thumbnails larger than this are ignored.
const MAX_THUMB_BYTES: u64 = 8 * 1024 * 1024;
/// Events arriving within this window are folded into one refresh.
const COALESCE: Duration = Duration::from_millis(60);
/// How long [`send`] waits for the worker before using media keys.
const CMD_TIMEOUT: Duration = Duration::from_millis(1500);

static GAME_FOCUS: AtomicBool = AtomicBool::new(false);
static GEN: AtomicU64 = AtomicU64::new(0);

/// While `true`, new album art is not decoded (no WIC work during games).
pub fn set_game_focus(active: bool) {
    GAME_FOCUS.store(active, Ordering::Relaxed);
}

/// Where the current track is. Kept apart from [`NowPlaying`], so a ticking position never
/// repaints surfaces that only show the title.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Timeline {
    position: Duration,
    pub length: Duration,
    at: Instant,
    playing: bool,
}

impl Timeline {
    pub fn new(position: Duration, length: Duration, playing: bool) -> Self {
        Self { position, length, at: Instant::now(), playing }
    }

    /// Position now: players report it only now and then.
    pub fn position(&self) -> Duration {
        let run = if self.playing { self.at.elapsed() } else { Duration::ZERO };
        (self.position + run).min(self.length)
    }
}

static TIMELINE: Mutex<Option<Timeline>> = Mutex::new(None);

/// Position in the current track; `None` when the player does not report one (live streams).
pub fn timeline() -> Option<Timeline> {
    *TIMELINE.lock().ok()?
}

fn sync_timeline(session: Option<&Session>) {
    let next = session.and_then(|s| {
        let playing = s.GetPlaybackInfo().and_then(|i| i.PlaybackStatus()).is_ok_and(|p| p == WinStatus::Playing);
        let t = s.GetTimelineProperties().ok()?;
        let span = |v: windows::Foundation::TimeSpan| Duration::from_nanos(v.Duration.max(0) as u64 * 100);
        let start = span(t.StartTime().ok()?);
        let length = span(t.EndTime().ok()?).saturating_sub(start);
        // The report's own age, from Windows file time (100 ns since 1601).
        let stamp = t.LastUpdatedTime().map_or(0, |d| d.UniversalTime);
        let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?;
        let now = unix.as_nanos() as i64 / 100 + 116_444_736_000_000_000;
        let age = if playing && stamp > 0 { Duration::from_nanos((now - stamp).max(0) as u64 * 100) } else { Duration::ZERO };
        let position = span(t.Position().ok()?).saturating_sub(start) + age.min(length);
        (length >= Duration::from_secs(1)).then(|| Timeline::new(position, length, playing))
    });
    if let Ok(mut t) = TIMELINE.lock() {
        *t = next;
    }
}

type Listener = Arc<dyn Fn() + Send + Sync>;

enum Msg {
    Refresh,
    Timeline,
    SessionChanged,
    Cmd(MediaCmd, Sender<bool>),
}

/// Bounded queue capacity for the SMTC worker thread (notifications coalesce).
const MSG_QUEUE_CAP: usize = 64;

struct Mta(bool);

impl Mta {
    fn enter() -> Self {
        // SAFETY: dedicated thread COM init, balanced in Drop when this call succeeded.
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Mta {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful CoInitializeEx on this same thread.
            unsafe { CoUninitialize() };
        }
    }
}

struct Shared {
    now: Mutex<Option<NowPlaying>>,
    listener: Mutex<Option<Listener>>,
    tx: Mutex<Option<mpsc::SyncSender<Msg>>>,
}

fn shared() -> &'static Shared {
    static S: OnceLock<Shared> = OnceLock::new();
    S.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(MSG_QUEUE_CAP);
        let worker_tx = tx.clone();
        let ok = std::thread::Builder::new()
            .name("aether-smtc".into())
            .stack_size(512 * 1024)
            .spawn(move || worker(worker_tx, rx))
            .is_ok();
        Shared { now: Mutex::new(None), listener: Mutex::new(None), tx: Mutex::new(ok.then_some(tx)) }
    })
}

/// Registers the callback run (on the SMTC worker) whenever [`now_playing`] changes.
pub fn set_listener(f: impl Fn() + Send + Sync + 'static) {
    if let Ok(mut l) = shared().listener.lock() {
        *l = Some(Arc::new(f));
    }
}

/// Current media session, or `None` when nothing is registered with SMTC.
pub fn now_playing() -> Option<NowPlaying> {
    shared().now.lock().ok()?.clone()
}

/// Sends a transport command to the current session; falls back to media keys when SMTC is absent.
pub fn send(cmd: MediaCmd) -> Result<(), String> {
    let has_session = now_playing().is_some();
    if has_session {
        let (reply_tx, reply_rx) = mpsc::channel();
        let sent = shared()
            .tx
            .lock()
            .ok()
            .and_then(|t| t.as_ref().map(|t| t.try_send(Msg::Cmd(cmd, reply_tx)).is_ok()))
            .unwrap_or(false);
        if sent && reply_rx.recv_timeout(CMD_TIMEOUT).unwrap_or(false) {
            return Ok(());
        }
    }
    media_key(cmd);
    Ok(())
}

fn media_key(cmd: MediaCmd) {
    match cmd {
        MediaCmd::PlayPause => crate::media_play_pause(),
        MediaCmd::Next => crate::media_next(),
        MediaCmd::Prev => crate::media_prev(),
    }
}

fn publish(next: Option<NowPlaying>) {
    let s = shared();
    let changed = {
        let Ok(mut cur) = s.now.lock() else { return };
        if same_content(cur.as_ref(), next.as_ref()) {
            false
        } else {
            *cur = next.map(|mut n| {
                n.gen = GEN.fetch_add(1, Ordering::Relaxed) + 1;
                n
            });
            true
        }
    };
    if changed {
        let cb = s.listener.lock().ok().and_then(|l| l.clone());
        if let Some(cb) = cb {
            cb();
        }
    }
}

/// Equality ignoring `gen`.
fn same_content(a: Option<&NowPlaying>, b: Option<&NowPlaying>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.app == b.app
                && a.title == b.title
                && a.artist == b.artist
                && a.status == b.status
                && a.caps == b.caps
                && a.art.as_deref() == b.art.as_deref()
        }
        _ => false,
    }
}

/// Event tokens of the session we are subscribed to.
struct Subscribed {
    session: Session,
    props: i64,
    playback: i64,
    timeline: i64,
}

impl Subscribed {
    fn attach(session: Session, tx: &mpsc::SyncSender<Msg>) -> Option<Self> {
        let (t1, t2, t3) = (tx.clone(), tx.clone(), tx.clone());
        let props = session
            .MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| {
                let _ = t1.try_send(Msg::Refresh);
                Ok(())
            }))
            .ok()?;
        let playback = session
            .PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
                let _ = t2.try_send(Msg::Refresh);
                Ok(())
            }))
            .unwrap_or(0);
        let timeline = session
            .TimelinePropertiesChanged(&TypedEventHandler::new(move |_, _| {
                let _ = t3.try_send(Msg::Timeline);
                Ok(())
            }))
            .unwrap_or(0);
        Some(Self { session, props, playback, timeline })
    }
}

impl Drop for Subscribed {
    fn drop(&mut self) {
        let _ = self.session.RemoveMediaPropertiesChanged(self.props);
        if self.playback != 0 {
            let _ = self.session.RemovePlaybackInfoChanged(self.playback);
        }
        if self.timeline != 0 {
            let _ = self.session.RemoveTimelinePropertiesChanged(self.timeline);
        }
    }
}

/// Last decoded art, keyed by (app, title, artist).
#[derive(Default)]
struct ArtCache {
    key: String,
    art: Option<Arc<[u8]>>,
}

fn worker(tx: mpsc::SyncSender<Msg>, rx: Receiver<Msg>) {
    let _mta = Mta::enter();
    let Some(mgr) = Manager::RequestAsync().and_then(|op| op.get()).ok() else {
        // No SMTC (Server SKUs, policy): keep answering commands with media keys.
        drain_without_smtc(rx);
        return;
    };
    let t = tx.clone();
    let _session_token = mgr.CurrentSessionChanged(&TypedEventHandler::new(move |_, _| {
        let _ = t.try_send(Msg::SessionChanged);
        Ok(())
    }));
    let mut sub = mgr.GetCurrentSession().ok().and_then(|s| Subscribed::attach(s, &tx));
    let mut art = ArtCache::default();
    sync_timeline(sub.as_ref().map(|s| &s.session));
    publish(read_session(sub.as_ref().map(|s| &s.session), &mut art));
    loop {
        let Ok(first) = rx.recv() else { return };
        let mut refresh = false;
        let mut resubscribe = false;
        let mut handle = |m: Msg, sub: &Option<Subscribed>| match m {
            Msg::Refresh => refresh = true,
            // Read below with everything else.
            Msg::Timeline => {}
            Msg::SessionChanged => resubscribe = true,
            Msg::Cmd(cmd, reply) => {
                let _ = reply.send(sub.as_ref().is_some_and(|s| run_cmd(&s.session, cmd)));
            }
        };
        handle(first, &sub);
        // Fold bursts (title + artist + art arrive as separate events).
        loop {
            match rx.recv_timeout(COALESCE) {
                Ok(m) => handle(m, &sub),
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        if resubscribe {
            drop(sub.take());
            sub = mgr.GetCurrentSession().ok().and_then(|s| Subscribed::attach(s, &tx));
            refresh = true;
        }
        sync_timeline(sub.as_ref().map(|s| &s.session));
        if refresh {
            publish(read_session(sub.as_ref().map(|s| &s.session), &mut art));
        }
    }
}

fn drain_without_smtc(rx: Receiver<Msg>) {
    while let Ok(m) = rx.recv() {
        if let Msg::Cmd(_, reply) = m {
            let _ = reply.send(false);
        }
    }
}

fn run_cmd(s: &Session, cmd: MediaCmd) -> bool {
    let op = match cmd {
        MediaCmd::PlayPause => s.TryTogglePlayPauseAsync(),
        MediaCmd::Next => s.TrySkipNextAsync(),
        MediaCmd::Prev => s.TrySkipPreviousAsync(),
    };
    op.and_then(|o| o.get()).unwrap_or(false)
}

fn read_session(session: Option<&Session>, art: &mut ArtCache) -> Option<NowPlaying> {
    let s = session?;
    let aumid = s.SourceAppUserModelId().map(|h| h.to_string()).unwrap_or_default();
    let props = s.TryGetMediaPropertiesAsync().and_then(|op| op.get()).ok();
    let title = props.as_ref().and_then(|p| p.Title().ok()).map(|h| h.to_string()).unwrap_or_default();
    let artist = props.as_ref().and_then(|p| p.Artist().ok()).map(|h| h.to_string()).unwrap_or_default();
    let info = s.GetPlaybackInfo().ok();
    let status = info.as_ref().and_then(|i| i.PlaybackStatus().ok()).map(map_status).unwrap_or_default();
    let caps = info
        .as_ref()
        .and_then(|i| i.Controls().ok())
        .map(|c| {
            let mut bits = 0;
            if c.IsPlayPauseToggleEnabled().unwrap_or(false) {
                bits |= media_caps::PLAY_PAUSE;
            }
            if c.IsNextEnabled().unwrap_or(false) {
                bits |= media_caps::NEXT;
            }
            if c.IsPreviousEnabled().unwrap_or(false) {
                bits |= media_caps::PREV;
            }
            bits
        })
        .unwrap_or(0);
    if title.trim().is_empty() && artist.trim().is_empty() && status == PlaybackStatus::Stopped {
        return None;
    }
    let app = friendly_app(&aumid);
    let key = format!("{aumid}\u{1}{title}\u{1}{artist}");
    if art.key != key && !GAME_FOCUS.load(Ordering::Relaxed) {
        art.key = key;
        art.art = props.as_ref().and_then(|p| p.Thumbnail().ok()).and_then(|t| decode_thumbnail(&t));
    } else if art.key != key {
        // Game in focus: no decode now, and never show the previous track's art.
        art.art = None;
    }
    Some(NowPlaying {
        app: Arc::from(app),
        title: title.trim().into(),
        artist: artist.trim().into(),
        status,
        caps,
        art: art.art.clone(),
        gen: 0,
    })
}

fn map_status(s: WinStatus) -> PlaybackStatus {
    match s {
        WinStatus::Playing => PlaybackStatus::Playing,
        WinStatus::Paused => PlaybackStatus::Paused,
        _ => PlaybackStatus::Stopped,
    }
}

/// `Spotify.exe` -> `Spotify`, `308046B0AF4A39CB` -> `Firefox`, packaged AUMIDs -> app name.
fn friendly_app(aumid: &str) -> String {
    let l = aumid.trim().to_lowercase();
    let known = [
        ("308046b0af4a39cb", "Firefox"),
        ("firefox", "Firefox"),
        ("msedge", "Microsoft Edge"),
        ("chrome", "Chrome"),
        ("brave", "Brave"),
        ("opera", "Opera"),
        ("spotify", "Spotify"),
        ("zunemusic", "Media Player"),
        ("zunevideo", "Movies & TV"),
        ("vlc", "VLC"),
        ("foobar2000", "foobar2000"),
        ("musicbee", "MusicBee"),
        ("tidal", "TIDAL"),
        ("discord", "Discord"),
    ];
    if let Some((_, name)) = known.iter().find(|(k, _)| l.contains(k)) {
        return (*name).to_string();
    }
    let base = aumid.trim();
    let base = match base.split_once('!') {
        Some((family, _)) => family.split('_').next().unwrap_or(family),
        None => base,
    };
    let base = base.rsplit(['\\', '/']).next().unwrap_or(base);
    let base = base.strip_suffix(".exe").or_else(|| base.strip_suffix(".EXE")).unwrap_or(base);
    let base = base.rsplit('.').next().unwrap_or(base);
    let clean = base.replace(['_', '-'], " ");
    let mut c = clean.trim().chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => "Media".into(),
    }
}

/// Reads the thumbnail stream and decodes it to `ART_PX`² premultiplied BGRA.
fn decode_thumbnail(r: &IRandomAccessStreamReference) -> Option<Arc<[u8]>> {
    let stream = r.OpenReadAsync().ok()?.get().ok()?;
    let size = stream.Size().ok()?;
    if size == 0 || size > MAX_THUMB_BYTES {
        return None;
    }
    let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0).ok()?).ok()?;
    let loaded = reader.LoadAsync(size as u32).ok()?.get().ok()?;
    let mut bytes = vec![0u8; loaded as usize];
    reader.ReadBytes(&mut bytes).ok()?;
    decode_bgra(&bytes, ART_PX).map(Arc::from)
}

/// WIC decode of an encoded image to a centre-cropped `edge`² premultiplied BGRA square.
pub fn decode_bgra(encoded: &[u8], edge: u32) -> Option<Vec<u8>> {
    if encoded.is_empty() || edge == 0 {
        return None;
    }
    // SAFETY: COM on this MTA worker; `encoded` outlives the stream and every WIC object here.
    unsafe {
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream = f.CreateStream().ok()?;
        stream.InitializeFromMemory(encoded).ok()?;
        let dec = f.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad).ok()?;
        let frame = dec.GetFrame(0).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 {
            return None;
        }
        let side = w.min(h);
        let crop = WICRect { X: ((w - side) / 2) as i32, Y: ((h - side) / 2) as i32, Width: side as i32, Height: side as i32 };
        let clip = f.CreateBitmapClipper().ok()?;
        clip.Initialize(&frame, &crop).ok()?;
        let scaler = f.CreateBitmapScaler().ok()?;
        scaler.Initialize(&clip, edge, edge, WICBitmapInterpolationModeFant).ok()?;
        let conv = f.CreateFormatConverter().ok()?;
        conv.Initialize(&scaler, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)
            .ok()?;
        let stride = edge * 4;
        let mut out = vec![0u8; (stride * edge) as usize];
        conv.CopyPixels(std::ptr::null(), stride, &mut out).ok()?;
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn np(title: &str, gen: u64) -> NowPlaying {
        NowPlaying {
            app: "Spotify".into(),
            title: title.into(),
            artist: "A".into(),
            status: PlaybackStatus::Playing,
            caps: media_caps::PLAY_PAUSE,
            art: None,
            gen,
        }
    }

    #[test]
    fn app_names_are_friendly() {
        assert_eq!(friendly_app("Spotify.exe"), "Spotify");
        assert_eq!(friendly_app("308046B0AF4A39CB"), "Firefox");
        assert_eq!(friendly_app("MSEdge"), "Microsoft Edge");
        assert_eq!(friendly_app("Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"), "Media Player");
        assert_eq!(friendly_app("Contoso.CoolPlayer_abc123!App"), "CoolPlayer");
        assert_eq!(friendly_app(r"C:\Apps\my_player.exe"), "My player");
        assert_eq!(friendly_app(""), "Media");
    }

    #[test]
    fn content_equality_ignores_gen() {
        assert!(same_content(Some(&np("x", 1)), Some(&np("x", 9))));
        assert!(!same_content(Some(&np("x", 1)), Some(&np("y", 1))));
        assert!(same_content(None, None));
        assert!(!same_content(None, Some(&np("x", 1))));
    }

    /// 2x1 24-bit BMP (no checksums, so it can be built inline): red, blue.
    fn bmp_2x1() -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(b"BM");
        b.extend_from_slice(&(14u32 + 40 + 8).to_le_bytes());
        b.extend_from_slice(&[0, 0, 0, 0]);
        b.extend_from_slice(&(14u32 + 40).to_le_bytes());
        b.extend_from_slice(&40u32.to_le_bytes());
        b.extend_from_slice(&2i32.to_le_bytes());
        b.extend_from_slice(&1i32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&24u16.to_le_bytes());
        b.extend_from_slice(&[0; 24]);
        b.extend_from_slice(&[0, 0, 255, 255, 0, 0, 0, 0]);
        b
    }

    #[test]
    fn decodes_to_premultiplied_square() {
        // SAFETY: test thread joins the MTA.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let px = decode_bgra(&bmp_2x1(), 4).expect("WIC decodes BMP");
        assert_eq!(px.len(), 4 * 4 * 4);
        assert!(px.chunks_exact(4).all(|p| p[3] == 255));
        // Centre crop of 2x1 is one pixel wide; it must be a pure source colour.
        assert!(px.chunks_exact(4).all(|p| (p[2] == 255 && p[0] == 0) || (p[0] == 255 && p[2] == 0)));
        assert!(decode_bgra(&[], 4).is_none());
        assert!(decode_bgra(b"not an image", 4).is_none());
    }

    #[test]
    fn now_playing_reads_do_not_panic() {
        let _ = now_playing();
        set_game_focus(true);
        set_game_focus(false);
    }
}
