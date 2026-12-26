//! UI Automation for the custom-drawn surfaces: what Narrator and other assistive tools read.
//!
//! A surface hands over what it already has after a paint: its texts and its hit targets. [`tree`]
//! turns them into named elements, [`publish`] makes them visible to clients, and an invoke is a
//! click on the element, so every action keeps its one implementation.
//!
//! Nothing is built until a client asks a window for its root object ([`get_object`]), and
//! `uiautomationcore.dll` is loaded only then. Clients call the provider on their own threads: it
//! reads an immutable snapshot and posts messages, never touching the state of the surface.

use std::collections::HashMap;
use std::ffi::c_void;
use std::fmt::Debug;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, OnceLock};

use parking_lot::Mutex;
use windows::core::{implement, s, w, Error, IUnknown, Interface, Result, BOOL, BSTR, HRESULT, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED, SAFEARRAY};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetForegroundWindow, IsWindow, PostMessageW, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
};

use crate::scene::{Canvas, Cmd, Rect};

/// `lParam` of the `WM_GETOBJECT` that asks for a UI Automation provider.
const ROOT_OBJECT: i32 = -25;
const GONE: HRESULT = HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32);
/// Longest name handed to a client.
const NAME_MAX: usize = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Role {
    #[default]
    Button,
    Switch,
    Item,
    MenuItem,
    Edit,
    /// Read-only here: a press sets the value under the pointer, which a client cannot aim.
    Slider,
    Text,
}

/// What a surface knows about a hit target beyond its texts.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Info {
    /// `None`: the texts drawn on it, else the name of its action.
    pub name: Option<String>,
    /// Said before the drawn texts when there is no `name` ("Sound", then "91%").
    pub label: Option<String>,
    pub role: Role,
    pub checked: Option<bool>,
    pub value: Option<String>,
    pub selected: bool,
    pub focused: bool,
}

/// One element; `rect` and `at` are client pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    id: u64,
    pub rect: [i32; 4],
    /// Where a click reaches this element and nothing on top of it; `None` for plain text.
    pub at: Option<(i32, i32)>,
    pub info: Info,
    /// Named after its action because nothing readable is drawn on it.
    pub guessed: bool,
}

impl Node {
    pub fn name(&self) -> &str {
        self.info.name.as_deref().unwrap_or("")
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Tree {
    pub name: String,
    pub nodes: Vec<Node>,
}

/// The words of a label: icon glyphs live in the private use area and say nothing.
fn words(s: &str) -> String {
    let clean: String = s.chars().filter(|c| !matches!(c, '\u{E000}'..='\u{F8FF}') && !c.is_control()).collect();
    clean.trim().chars().take(NAME_MAX).collect()
}

/// `ClearSearch(3)` → "Clear search", the name of last resort.
fn action_words(debug: &str) -> String {
    let head: String = debug.chars().take_while(|c| c.is_alphanumeric()).collect();
    let mut out = String::new();
    for (i, c) in head.chars().enumerate() {
        if i > 0 && c.is_uppercase() {
            out.push(' ');
        }
        if i > 0 {
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

fn hashed(v: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

fn center(r: &Rect) -> (f32, f32) {
    (r.x + r.w * 0.5, r.y + r.h * 0.5)
}

/// Texts of a display list with where they are drawn.
pub fn texts(cmds: &[Cmd]) -> impl Iterator<Item = (Rect, &str)> {
    cmds.iter().filter_map(|c| match c {
        Cmd::Text { rect, text, .. } | Cmd::TextWrap { rect, text, .. } => Some((*rect, &**text)),
        _ => None,
    })
}

/// Elements of one frame. `describe` returns `None` for targets that are not controls. DIPs are
/// placed at `origin` (client pixels) times `scale`. Pure.
pub fn tree<'a, A: Debug>(
    name: &str,
    texts: impl Iterator<Item = (Rect, &'a str)>,
    hits: &[(Rect, A)],
    (origin, scale): ((i32, i32), f32),
    describe: impl Fn(&A) -> Option<Info>,
) -> Tree {
    let px = |v: f32, o: i32| (v * scale).round() as i32 + o;
    let to_px = |r: &Rect| [px(r.x, origin.0), px(r.y, origin.1), px(r.right(), origin.0), px(r.bottom(), origin.1)];
    let texts: Vec<(Rect, String)> = texts.map(|(r, t)| (r, words(t))).filter(|(_, t)| !t.is_empty()).collect();
    // A label belongs to the smallest target it is drawn on.
    let owner: Vec<Option<usize>> = texts
        .iter()
        .map(|(r, _)| {
            let area = |i: &usize| hits[*i].0.w * hits[*i].0.h;
            (0..hits.len()).filter(|&i| hits[i].0.contains(center(r))).min_by(|a, b| area(a).total_cmp(&area(b)))
        })
        .collect();
    let mut seen: HashMap<u64, u32> = HashMap::new();
    let mut id_of = |key: u64| {
        let n = seen.entry(key).or_insert(0);
        *n += 1;
        hashed((key, *n))
    };
    let mut nodes: Vec<Node> = Vec::with_capacity(hits.len());
    for (i, (r, a)) in hits.iter().enumerate() {
        let Some(mut info) = describe(a) else { continue };
        let on_top = |fx: f32, fy: f32| {
            let p = (r.x + r.w * fx, r.y + r.h * fy);
            (hits.iter().rposition(|(o, _)| o.contains(p)) == Some(i)).then_some(p)
        };
        // Fully covered targets cannot be clicked either.
        let Some(p) = [0.5, 0.25, 0.75, 0.08, 0.92].iter().find_map(|f| on_top(*f, 0.5)) else { continue };
        let action = format!("{a:?}");
        let mut guessed = false;
        if info.name.as_deref().is_none_or(|n| n.trim().is_empty()) {
            let drawn = (0..texts.len()).filter(|&t| owner[t] == Some(i)).map(|t| texts[t].1.as_str());
            let own: Vec<&str> = info.label.as_deref().into_iter().chain(drawn).collect();
            guessed = own.is_empty();
            let joined: String = own.join(", ").chars().take(NAME_MAX).collect();
            info.name = Some(if joined.is_empty() { action_words(&action) } else { joined });
        }
        nodes.push(Node { id: id_of(hashed(&action)), rect: to_px(r), at: Some((px(p.0, origin.0), px(p.1, origin.1))), info, guessed });
    }
    // Plain text goes before the control it stands above or beside.
    for (t, (r, text)) in texts.iter().enumerate() {
        if owner[t].is_some_and(|i| describe(&hits[i].1).is_some()) {
            continue;
        }
        let rect = to_px(r);
        let info = Info { name: Some(text.clone()), role: Role::Text, ..Info::default() };
        let node = Node { id: id_of(hashed(text)), rect, at: None, info, guessed: false };
        let below = |n: &Node| n.at.is_some() && n.rect[1] >= rect[1] && n.rect[0] < rect[2].max(rect[0] + 1) && n.rect[2] > rect[0];
        let at = nodes.iter().position(below).unwrap_or(nodes.len());
        nodes.insert(at, node);
    }
    let name = match name {
        "" => nodes.iter().find(|n| n.info.role == Role::Text).map_or("Snow", Node::name).to_string(),
        n => n.to_string(),
    };
    Tree { name, nodes }
}

/// [`tree`] of a canvas. The target inside the drawn focus ring has the focus.
pub fn canvas_tree<A: Debug + PartialEq>(name: &str, c: &Canvas<A>, place: ((i32, i32), f32), describe: impl Fn(&A) -> Option<Info>) -> Tree {
    let ring = c.cmds.iter().rev().find_map(|cmd| match cmd {
        Cmd::StrokeRect { rect, width, color, .. } if *width == crate::widgets::RING_W && color >> 8 == c.pal.accent >> 8 => Some(rect.inset(3.0, 3.0)),
        _ => None,
    });
    let ringed = ring.and_then(|r| {
        let near = |o: &Rect| [o.x - r.x, o.y - r.y, o.right() - r.right(), o.bottom() - r.bottom()].iter().all(|d| d.abs() <= 2.5);
        c.hits.iter().rev().find(|(o, _)| near(o)).map(|(_, a)| a)
    });
    tree(name, texts(&c.cmds), &c.hits, place, |a| {
        let mut info = describe(a)?;
        info.focused |= ringed == Some(a);
        Some(info)
    })
}

// ---- Published snapshots -----------------------------------------------------------------------

/// A client asked at least once; before that no surface builds anything.
static ASKED: AtomicBool = AtomicBool::new(false);
static TREES: Mutex<Option<HashMap<isize, Arc<Tree>>>> = Mutex::new(None);

fn snapshot(hwnd: isize) -> Option<Arc<Tree>> {
    TREES.lock().as_ref()?.get(&hwnd).cloned()
}

/// Makes the elements of a frame available. `build` runs only once a client has asked.
pub fn publish(hwnd: HWND, build: impl FnOnce() -> Tree) {
    if !ASKED.load(Ordering::Relaxed) || hwnd.is_invalid() {
        return;
    }
    let (key, new) = (hwnd.0 as isize, Arc::new(build()));
    let old = {
        let mut g = TREES.lock();
        let trees = g.get_or_insert_default();
        if trees.get(&key).is_some_and(|t| **t == *new) {
            return;
        }
        if !trees.contains_key(&key) {
            // SAFETY: plain query; stale handles return false.
            trees.retain(|h, _| unsafe { IsWindow(Some(HWND(*h as *mut c_void))) }.as_bool());
        }
        trees.insert(key, new.clone())
    };
    let ids = |t: &Tree| t.nodes.iter().map(|n| n.id).collect::<Vec<_>>();
    if old.as_ref().is_none_or(|o| ids(o) != ids(&new)) {
        raise(Event::Structure(key));
    }
    let focus = |t: &Tree| t.nodes.iter().find(|n| n.info.focused).map(|n| n.id);
    if let Some(id) = focus(&new).filter(|id| old.as_ref().and_then(|o| focus(o)) != Some(*id)) {
        raise(Event::Focus(key, id));
    }
}

/// Says `text` through the screen reader without moving the focus (a banner that asks something).
pub fn announce(hwnd: HWND, text: &str) {
    if ASKED.load(Ordering::Relaxed) && !hwnd.is_invalid() {
        raise(Event::Say(hwnd.0 as isize, text.to_string()));
    }
}

/// Answers `WM_GETOBJECT`; `None` leaves the message to `DefWindowProc`. `repaint` draws the frame
/// that publishes the first snapshot.
pub fn get_object(hwnd: HWND, wp: WPARAM, lp: LPARAM, repaint: impl FnOnce()) -> Option<LRESULT> {
    if lp.0 as i32 != ROOT_OBJECT {
        return None;
    }
    let api = api()?;
    if !ASKED.swap(true, Ordering::Relaxed) || snapshot(hwnd.0 as isize).is_none() {
        repaint();
    }
    let root: IRawElementProviderSimple = Element { hwnd: hwnd.0 as isize, id: None }.into();
    // SAFETY: called while handling WM_GETOBJECT with its own parameters; the callee takes its own reference.
    Some(unsafe { (api.answer)(hwnd, wp, lp, root.as_raw()) })
}

// ---- uiautomationcore.dll ----------------------------------------------------------------------

struct Api {
    answer: unsafe extern "system" fn(HWND, WPARAM, LPARAM, *mut c_void) -> LRESULT,
    host: unsafe extern "system" fn(HWND, *mut *mut c_void) -> HRESULT,
    event: unsafe extern "system" fn(*mut c_void, UIA_EVENT_ID) -> HRESULT,
    structure: unsafe extern "system" fn(*mut c_void, StructureChangeType, *mut i32, i32) -> HRESULT,
    /// Windows 10 1709 and later.
    say: Option<unsafe extern "system" fn(*mut c_void, NotificationKind, NotificationProcessing, *mut c_void, *mut c_void) -> HRESULT>,
}

/// The functions used, loaded on first need so that a PC without assistive tools never maps the DLL.
fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| {
        // SAFETY: a system DLL from System32, never unloaded; the signatures are those of uiautomationcoreapi.h.
        unsafe {
            let dll = LoadLibraryExW(w!("uiautomationcore.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            Some(Api {
                answer: std::mem::transmute::<unsafe extern "system" fn() -> isize, _>(GetProcAddress(dll, s!("UiaReturnRawElementProvider"))?),
                host: std::mem::transmute::<unsafe extern "system" fn() -> isize, _>(GetProcAddress(dll, s!("UiaHostProviderFromHwnd"))?),
                event: std::mem::transmute::<unsafe extern "system" fn() -> isize, _>(GetProcAddress(dll, s!("UiaRaiseAutomationEvent"))?),
                structure: std::mem::transmute::<unsafe extern "system" fn() -> isize, _>(GetProcAddress(dll, s!("UiaRaiseStructureChangedEvent"))?),
                say: GetProcAddress(dll, s!("UiaRaiseNotificationEvent")).map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, _>(f)),
            })
        }
    })
    .as_ref()
}

enum Event {
    Structure(isize),
    Focus(isize, u64),
    Say(isize, String),
}

/// Raises events from their own thread: a slow client never holds up a paint.
/// Bounded queue so an unresponsive assistive client cannot grow memory unboundedly.
fn raise(e: Event) {
    const UIA_EVENT_CAP: usize = 128;
    static TX: OnceLock<Option<mpsc::SyncSender<Event>>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Event>(UIA_EVENT_CAP);
        std::thread::Builder::new().name("aether-uia".into()).stack_size(256 * 1024).spawn(move || events(rx)).ok().map(|_| tx)
    });
    if let Some(tx) = tx {
        let _ = tx.try_send(e);
    }
}

fn events(rx: mpsc::Receiver<Event>) {
    let Some(api) = api() else { return };
    // SAFETY: this thread's own apartment, kept until the process ends.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    for e in rx {
        let (hwnd, id) = match &e {
            Event::Structure(h) | Event::Say(h, _) => (*h, None),
            Event::Focus(h, id) => (*h, Some(*id)),
        };
        let el: IRawElementProviderSimple = Element { hwnd, id }.into();
        // SAFETY: `el` and the strings live across the calls.
        unsafe {
            let _ = match &e {
                Event::Structure(_) => (api.structure)(el.as_raw(), StructureChangeType_ChildrenInvalidated, std::ptr::null_mut(), 0),
                Event::Focus(..) => (api.event)(el.as_raw(), UIA_AutomationFocusChangedEventId),
                Event::Say(_, text) => {
                    let (text, activity) = (BSTR::from(text.as_str()), BSTR::from("Snow"));
                    api.say.map_or(HRESULT(0), |say| {
                        say(
                            el.as_raw(),
                            NotificationKind_Other,
                            NotificationProcessing_ImportantAll,
                            std::mem::transmute_copy(&text),
                            std::mem::transmute_copy(&activity),
                        )
                    })
                }
            };
        }
    }
}

// ---- Provider ----------------------------------------------------------------------------------

/// The window (`id` = `None`) or one element of it.
#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IRawElementProviderFragmentRoot,
    IInvokeProvider,
    IToggleProvider,
    ISelectionItemProvider,
    IValueProvider
)]
struct Element {
    hwnd: isize,
    id: Option<u64>,
}

/// A null result with success, which UI Automation reads as "none".
fn none<T>() -> Result<T> {
    Err(Error::empty())
}

impl Element {
    fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut c_void)
    }

    fn tree(&self) -> Arc<Tree> {
        snapshot(self.hwnd).unwrap_or_default()
    }

    fn node(&self) -> Result<Node> {
        let id = self.id.ok_or_else(|| Error::from(GONE))?;
        self.tree().nodes.iter().find(|n| n.id == id).cloned().ok_or_else(|| Error::from(GONE))
    }

    fn at(&self, id: Option<u64>) -> IRawElementProviderFragment {
        Element { hwnd: self.hwnd, id }.into()
    }

    fn click(&self) -> Result<()> {
        let node = self.node()?;
        let (x, y) = node.at.filter(|_| node.info.role != Role::Slider).ok_or_else(|| Error::from(HRESULT(UIA_E_NOTSUPPORTED as i32)))?;
        let lp = LPARAM(((y as u16 as isize) << 16) | x as u16 as isize);
        // SAFETY: posts to a window of this process; a closed one only fails.
        unsafe {
            PostMessageW(Some(self.hwnd()), WM_MOUSEMOVE, WPARAM(0), lp)?;
            PostMessageW(Some(self.hwnd()), WM_LBUTTONDOWN, WPARAM(1), lp)?;
            PostMessageW(Some(self.hwnd()), WM_LBUTTONUP, WPARAM(0), lp)
        }
    }

    fn is_foreground(&self) -> bool {
        // SAFETY: plain query.
        unsafe { GetForegroundWindow() == self.hwnd() }
    }
}

#[allow(non_upper_case_globals)]
impl IRawElementProviderSimple_Impl for Element_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }

    fn GetPatternProvider(&self, pattern: UIA_PATTERN_ID) -> Result<IUnknown> {
        let Ok(n) = self.node() else { return none() };
        let on = match pattern {
            UIA_InvokePatternId => n.at.is_some() && !matches!(n.info.role, Role::Switch | Role::Slider),
            UIA_TogglePatternId => n.info.checked.is_some(),
            UIA_SelectionItemPatternId => n.info.role == Role::Item,
            UIA_ValuePatternId => n.info.value.is_some(),
            _ => false,
        };
        if !on {
            return none();
        }
        let same: IRawElementProviderSimple = Element { hwnd: self.hwnd, id: self.id }.into();
        same.cast()
    }

    fn GetPropertyValue(&self, property: UIA_PROPERTY_ID) -> Result<VARIANT> {
        if self.id.is_none() {
            return Ok(match property {
                UIA_NamePropertyId => self.tree().name.as_str().into(),
                UIA_ControlTypePropertyId => UIA_PaneControlTypeId.0.into(),
                UIA_FrameworkIdPropertyId => "Snow".into(),
                _ => VARIANT::default(),
            });
        }
        let n = self.node()?;
        let control = n.info.role != Role::Text;
        Ok(match property {
            UIA_NamePropertyId => n.name().into(),
            UIA_AutomationIdPropertyId => format!("{:016x}", n.id).as_str().into(),
            UIA_ControlTypePropertyId => match n.info.role {
                Role::Button | Role::Switch => UIA_ButtonControlTypeId,
                Role::Item => UIA_ListItemControlTypeId,
                Role::MenuItem => UIA_MenuItemControlTypeId,
                Role::Edit => UIA_EditControlTypeId,
                Role::Slider => UIA_SliderControlTypeId,
                Role::Text => UIA_TextControlTypeId,
            }
            .0
            .into(),
            UIA_FrameworkIdPropertyId => "Snow".into(),
            UIA_IsEnabledPropertyId | UIA_IsControlElementPropertyId | UIA_IsContentElementPropertyId => true.into(),
            UIA_IsKeyboardFocusablePropertyId => control.into(),
            UIA_HasKeyboardFocusPropertyId => (n.info.focused && self.is_foreground()).into(),
            _ => VARIANT::default(),
        })
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        if self.id.is_some() {
            return none();
        }
        let api = api().ok_or_else(|| Error::from(GONE))?;
        let mut p = std::ptr::null_mut();
        // SAFETY: valid out pointer; on success it holds one reference that `from_raw` takes over.
        unsafe {
            (api.host)(self.hwnd(), &mut p).ok()?;
            if p.is_null() { none() } else { Ok(IRawElementProviderSimple::from_raw(p)) }
        }
    }
}

#[allow(non_upper_case_globals)]
impl IRawElementProviderFragment_Impl for Element_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        let tree = self.tree();
        let nodes = &tree.nodes;
        let to = match (self.id, direction) {
            (None, NavigateDirection_FirstChild) => nodes.first(),
            (None, NavigateDirection_LastChild) => nodes.last(),
            (Some(_), NavigateDirection_Parent) => return Ok(self.at(None)),
            (Some(id), NavigateDirection_NextSibling | NavigateDirection_PreviousSibling) => {
                let i = nodes.iter().position(|n| n.id == id).ok_or_else(|| Error::from(GONE))?;
                if direction == NavigateDirection_NextSibling { nodes.get(i + 1) } else { i.checked_sub(1).map(|i| &nodes[i]) }
            }
            _ => None,
        };
        to.map_or_else(none, |n| Ok(self.at(Some(n.id))))
    }

    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        let Some(id) = self.id else { return none() };
        let parts = [UiaAppendRuntimeId as i32, (id >> 32) as i32, id as i32];
        // SAFETY: a new vector of three VT_I4, each written from a live i32; the caller frees it.
        unsafe {
            let a = SafeArrayCreateVector(VT_I4, 0, parts.len() as u32);
            if a.is_null() {
                return Err(Error::from(windows::Win32::Foundation::E_OUTOFMEMORY));
            }
            for (i, v) in parts.iter().enumerate() {
                SafeArrayPutElement(a, &(i as i32), std::ptr::from_ref(v).cast())?;
            }
            Ok(a)
        }
    }

    fn BoundingRectangle(&self) -> Result<UiaRect> {
        let mut rc = windows::Win32::Foundation::RECT::default();
        let mut p = POINT::default();
        // SAFETY: queries on our own window into sized locals.
        unsafe {
            GetClientRect(self.hwnd(), &mut rc)?;
            if !ClientToScreen(self.hwnd(), &mut p).as_bool() {
                return Err(Error::from(GONE));
            }
        }
        let [l, t, r, b] = if self.id.is_some() { self.node()?.rect } else { [0, 0, rc.right, rc.bottom] };
        Ok(UiaRect { left: f64::from(l + p.x), top: f64::from(t + p.y), width: f64::from(r - l), height: f64::from(b - t) })
    }

    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        none()
    }

    /// The keyboard stays where the surface keeps it; an invoke works without focus.
    fn SetFocus(&self) -> Result<()> {
        Ok(())
    }

    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        Ok(Element { hwnd: self.hwnd, id: None }.into())
    }
}

impl IRawElementProviderFragmentRoot_Impl for Element_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> {
        let mut p = POINT { x: x as i32, y: y as i32 };
        // SAFETY: converts a local point against our own window.
        unsafe {
            let _ = ScreenToClient(self.hwnd(), &mut p);
        }
        let tree = self.tree();
        let hit = tree.nodes.iter().rfind(|n| p.x >= n.rect[0] && p.x < n.rect[2] && p.y >= n.rect[1] && p.y < n.rect[3]);
        Ok(self.at(hit.map(|n| n.id)))
    }

    fn GetFocus(&self) -> Result<IRawElementProviderFragment> {
        self.tree().nodes.iter().find(|n| n.info.focused).map_or_else(none, |n| Ok(self.at(Some(n.id))))
    }
}

impl IInvokeProvider_Impl for Element_Impl {
    fn Invoke(&self) -> Result<()> {
        self.click()
    }
}

impl IToggleProvider_Impl for Element_Impl {
    fn Toggle(&self) -> Result<()> {
        self.click()
    }

    fn ToggleState(&self) -> Result<ToggleState> {
        Ok(match self.node()?.info.checked {
            Some(true) => ToggleState_On,
            Some(false) => ToggleState_Off,
            None => ToggleState_Indeterminate,
        })
    }
}

impl ISelectionItemProvider_Impl for Element_Impl {
    /// Choosing an item runs it here, so selecting alone does nothing.
    fn Select(&self) -> Result<()> {
        Err(Error::from(HRESULT(UIA_E_NOTSUPPORTED as i32)))
    }

    fn AddToSelection(&self) -> Result<()> {
        self.Select()
    }

    fn RemoveFromSelection(&self) -> Result<()> {
        self.Select()
    }

    fn IsSelected(&self) -> Result<BOOL> {
        Ok(self.node()?.info.selected.into())
    }

    fn SelectionContainer(&self) -> Result<IRawElementProviderSimple> {
        Ok(Element { hwnd: self.hwnd, id: None }.into())
    }
}

impl IValueProvider_Impl for Element_Impl {
    fn SetValue(&self, _: &PCWSTR) -> Result<()> {
        Err(Error::from(HRESULT(UIA_E_NOTSUPPORTED as i32)))
    }

    fn Value(&self) -> Result<BSTR> {
        Ok(BSTR::from(self.node()?.info.value.as_deref().unwrap_or("")))
    }

    fn IsReadOnly(&self) -> Result<BOOL> {
        Ok(true.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::WindowsAndMessaging::*;

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Act {
        Wifi,
        ClearSearch,
        Row(u32),
        Covered,
        Scrim,
    }

    fn sample() -> Tree {
        let r = Rect::new;
        let texts = [
            (r(10.0, 0.0, 100.0, 20.0), "Network"),
            (r(12.0, 24.0, 60.0, 20.0), "Wi-Fi"),
            (r(80.0, 24.0, 20.0, 20.0), "\u{E701}"),
            (r(12.0, 64.0, 60.0, 20.0), "Home"),
        ];
        let hits = [
            (r(0.0, 0.0, 400.0, 300.0), Act::Scrim),
            (r(0.0, 100.0, 40.0, 20.0), Act::Covered),
            (r(10.0, 20.0, 200.0, 30.0), Act::Wifi),
            (r(10.0, 60.0, 200.0, 30.0), Act::Row(7)),
            (r(170.0, 60.0, 40.0, 30.0), Act::ClearSearch),
            (r(0.0, 100.0, 40.0, 20.0), Act::Row(8)),
        ];
        tree("", texts.into_iter(), &hits, ((5, 6), 2.0), |a| {
            Some(match a {
                Act::Scrim => return None,
                Act::Wifi => Info { role: Role::Switch, checked: Some(true), ..Info::default() },
                Act::Row(i) => Info { role: Role::Item, selected: *i == 7, focused: *i == 7, ..Info::default() },
                _ => Info::default(),
            })
        })
    }

    #[test]
    fn controls_are_named_from_what_is_drawn_on_them() {
        let t = sample();
        let names: Vec<_> = t.nodes.iter().map(|n| (n.name(), n.info.role)).collect();
        assert_eq!(
            names,
            [("Network", Role::Text), ("Wi-Fi", Role::Switch), ("Home", Role::Item), ("Clear search", Role::Button), ("Row", Role::Item)],
            "the covered control and the scrim are left out"
        );
        assert_eq!(t.name, "Network");
        assert_eq!(t.nodes[1].rect, [25, 46, 425, 106], "pixels at the origin");
        assert_eq!(t.nodes[1].at, Some((225, 76)));
        assert_eq!(sample(), t, "ids are stable from frame to frame");
        let mut ids: Vec<_> = t.nodes.iter().map(|n| n.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), t.nodes.len());
    }

    unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        // SAFETY: test window procedure of a window made below.
        unsafe {
            match msg {
                WM_GETOBJECT => {
                    if let Some(r) = get_object(h, wp, lp, || {}) {
                        return r;
                    }
                }
                WM_LBUTTONUP => {
                    SetWindowLongPtrW(h, GWLP_USERDATA, lp.0);
                }
                _ => {}
            }
            DefWindowProcW(h, msg, wp, lp)
        }
    }

    /// The whole way of a screen reader: find the window's elements, read them, press one.
    #[test]
    fn a_client_reads_and_presses_the_elements_of_a_window() {
        // SAFETY: a hidden window of this thread; the client runs on another thread while this one pumps.
        unsafe {
            let class = w!("AetherUiaTest");
            RegisterClassExW(&WNDCLASSEXW { cbSize: size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(proc_), lpszClassName: class, ..Default::default() });
            let hwnd = CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, class, w!(""), WS_POPUP, 40, 50, 800, 600, None, None, None, None).unwrap();
            // Nothing is built before a client asks.
            if !ASKED.load(Ordering::Relaxed) {
                publish(hwnd, || panic!("built without a client"));
            }
            ASKED.store(true, Ordering::Relaxed);
            publish(hwnd, sample);
            let raw = hwnd.0 as isize;
            let client = std::thread::spawn(move || -> Result<Vec<(String, i32, bool)>> {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
                let root = uia.ElementFromHandle(HWND(raw as *mut c_void))?;
                assert_eq!(root.CurrentName()?.to_string(), "Network");
                let all = root.FindAll(TreeScope_Children, &uia.CreateTrueCondition()?)?;
                let mut out = Vec::new();
                for i in 0..all.Length()? {
                    let e = all.GetElement(i)?;
                    let r = e.CurrentBoundingRectangle()?;
                    assert!(r.right > r.left && r.left >= 40 && r.top >= 50, "{r:?}");
                    let name = e.CurrentName()?.to_string();
                    let mut on = false;
                    if name == "Wi-Fi" {
                        let t: IUIAutomationTogglePattern = e.GetCurrentPatternAs(UIA_TogglePatternId)?;
                        on = t.CurrentToggleState()? == ToggleState_On;
                    }
                    if name == "Home" {
                        let s: IUIAutomationSelectionItemPattern = e.GetCurrentPatternAs(UIA_SelectionItemPatternId)?;
                        on = s.CurrentIsSelected()?.as_bool();
                        let p: IUIAutomationInvokePattern = e.GetCurrentPatternAs(UIA_InvokePatternId)?;
                        p.Invoke()?;
                    }
                    out.push((name, e.CurrentControlType()?.0, on));
                }
                Ok(out)
            });
            let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
            let mut m = MSG::default();
            while std::time::Instant::now() < end && !(client.is_finished() && GetWindowLongPtrW(hwnd, GWLP_USERDATA) != 0) {
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&m);
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            assert!(client.is_finished(), "the client got no answer");
            let got = client.join().unwrap().unwrap();
            let want = [
                ("Network", UIA_TextControlTypeId.0, false),
                ("Wi-Fi", UIA_ButtonControlTypeId.0, true),
                ("Home", UIA_ListItemControlTypeId.0, true),
                ("Clear search", UIA_ButtonControlTypeId.0, false),
                ("Row", UIA_ListItemControlTypeId.0, false),
            ];
            assert_eq!(got, want.map(|(n, t, on)| (n.to_string(), t, on)));
            let at = sample().nodes[2].at.unwrap();
            assert_eq!(GetWindowLongPtrW(hwnd, GWLP_USERDATA), ((at.1 as isize) << 16) | at.0 as isize, "the press reached the row");
            let _ = DestroyWindow(hwnd);
        }
    }

    #[test]
    fn invalid_and_destroyed_windows_fail_safely_in_uia() {
        // Invalid HWND: publish, announce and get_object never panic or publish stale trees.
        publish(HWND::default(), sample);
        announce(HWND::default(), "ignored");
        assert!(get_object(HWND::default(), WPARAM(0), LPARAM(0), || panic!("wrong lParam")).is_none());
        // Provider operations against a dead window handle return GONE cleanly instead of panicking.
        let el = Element { hwnd: 0, id: Some(12345) };
        assert!(el.node().is_err());
        assert!(el.click().is_err());
    }
}
