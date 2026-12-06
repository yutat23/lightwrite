//! Screen readers for the parts LightWrite draws itself (docs/WINDOWS-PORT.md, stage 5f): the
//! title bar's menus and buttons, the editor's scroll bars and the status bar. Each of those
//! windows answers `WM_GETOBJECT` with an AccessKit tree (UI Automation), built from what it
//! draws; the standard controls (text fields, lists, buttons) keep the system's.
//!
//! A window keeps an [`Access`] in its state. It builds its tree when asked (`get_object`) and
//! again after it changes (`update`, only once a screen reader has asked: `is_active`). Actions
//! (open a menu, press a button) may come on another thread: they are queued for that `Access`
//! and posted to the window as [`WM_APP_ACCESS_ACTION`], which takes them one at a time
//! ([`Access::take_action`]: one may run a modal loop, as a menu does). The queue is the
//! `Access`'s own, so a destroyed window's actions go with it and never reach a new window that
//! got the same handle. When the window is destroyed, [`disconnect`] tells UI Automation.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use accesskit::{ActionHandler, ActionRequest, ActivationHandler, Node, NodeId, Rect, Role, TreeId, TreeInfo, TreeUpdate};
use accesskit_windows::{Adapter, QueuedEvents};
use windows::Win32::Foundation::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Posted to a window when a screen reader asked one of its nodes to act.
pub const WM_APP_ACCESS_ACTION: u32 = WM_APP + 80;

/// Actions waiting for their window: the `Access` they are for (its number), the window's handle
/// (as a number, which can cross threads) and the request.
static PENDING: Mutex<Vec<(u64, isize, ActionRequest)>> = Mutex::new(Vec::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct Handler {
    id: u64,
    hwnd: isize,
}

fn post(hwnd: isize) {
    unsafe {
        let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_APP_ACCESS_ACTION, WPARAM(0), LPARAM(0));
    }
}

impl ActionHandler for Handler {
    fn do_action(&mut self, request: ActionRequest) {
        if let Ok(mut p) = PENDING.lock() {
            p.push((self.id, self.hwnd, request));
        }
        post(self.hwnd);
    }
}

struct Initial(Option<TreeUpdate>);

impl ActivationHandler for Initial {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        self.0.take()
    }
}

pub struct Access {
    id: u64,
    hwnd: isize,
    adapter: Adapter,
    /// A screen reader (or another UI Automation client) has asked for the tree.
    active: bool,
}

impl Access {
    /// Made when the window is created (not while it answers `WM_GETOBJECT`: AccessKit must start
    /// UI Automation first).
    pub fn new(hwnd: HWND) -> Access {
        let focused = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() } == hwnd;
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let hwnd = hwnd.0 as isize;
        Access { id, hwnd, adapter: Adapter::new(HWND(hwnd as *mut _), focused, Handler { id, hwnd }), active: false }
    }

    /// The oldest action queued for this window. If more wait, the window is told again: an
    /// action that runs a modal loop (a menu) lets the next one run inside it (which may decline
    /// it) instead of holding it until the loop ends.
    pub fn take_action(&self) -> Option<ActionRequest> {
        let mut p = PENDING.lock().ok()?;
        let i = p.iter().position(|(id, ..)| *id == self.id)?;
        let (.., request) = p.remove(i);
        if p.iter().any(|(id, ..)| *id == self.id) {
            post(self.hwnd);
        }
        Some(request)
    }

    /// `WM_GETOBJECT` with the window's tree now: the answer, or `None` for `DefWindowProc`.
    /// Turn it into an `LRESULT` (`.into()`) after the window's state is released: that asks UI
    /// Automation, which may send `WM_GETOBJECT` again.
    pub fn get_object(&mut self, wparam: WPARAM, lparam: LPARAM, tree: TreeUpdate) -> Option<impl Into<LRESULT>> {
        let r = self.adapter.handle_wm_getobject(wparam, lparam, &mut Initial(Some(tree)));
        if r.is_some() {
            self.active = true;
        }
        r
    }

    /// Whether a screen reader (or another UI Automation client) has asked for the tree: only
    /// then is it worth building again after a change.
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// The window changed: its new tree. Raise the events ([`raise`]) after the window's state is
    /// released.
    pub fn update(&mut self, tree: TreeUpdate) -> Option<QueuedEvents> {
        if !self.active {
            return None;
        }
        self.adapter.update_if_active(|| tree)
    }

    /// The window got or lost the keyboard focus.
    pub fn focus(&mut self, focused: bool) -> Option<QueuedEvents> {
        self.adapter.update_window_focus_state(focused)
    }
}

impl Drop for Access {
    fn drop(&mut self) {
        if let Ok(mut p) = PENDING.lock() {
            p.retain(|(id, ..)| *id != self.id);
        }
    }
}

/// The window is being destroyed (`WM_DESTROY`, outside its state): UI Automation lets go of what
/// it holds of the window's tree, if it was given one (`was_active`).
pub fn disconnect(hwnd: HWND, was_active: bool) {
    if was_active {
        unsafe {
            let _ = windows::Win32::UI::Accessibility::UiaReturnRawElementProvider(hwnd, WPARAM(0), LPARAM(0), None);
        }
    }
}

/// Raises `events` (outside the window's state).
pub fn raise(events: Option<QueuedEvents>) {
    if let Some(e) = events {
        e.raise();
    }
}

// MARK: Building trees

/// A rectangle in the window's client pixels.
pub fn bounds(l: f64, t: f64, r: f64, b: f64) -> Rect {
    Rect { x0: l, y0: t, x1: r, y1: b }
}

/// A node of `role` named `label`.
pub fn node(role: Role, label: &str) -> Node {
    let mut n = Node::new(role);
    if !label.is_empty() {
        n.set_label(label);
    }
    n
}

/// A whole tree: `root` (the window) first, then the rest; `focus` the node with the focus (the
/// root if there is no such node: AccessKit stops the program on a focus outside the tree).
pub fn tree(nodes: Vec<(u64, Node)>, focus: u64) -> TreeUpdate {
    let root = nodes.first().map_or(1, |(id, _)| *id);
    let focus = if nodes.iter().any(|(id, _)| *id == focus) { focus } else { root };
    TreeUpdate {
        nodes: nodes.into_iter().map(|(id, n)| (NodeId(id), n)).collect(),
        tree: Some(TreeInfo::new(NodeId(root))),
        tree_id: TreeId::ROOT,
        focus: NodeId(focus),
    }
}
