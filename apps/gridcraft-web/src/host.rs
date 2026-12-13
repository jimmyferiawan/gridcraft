//! Host modes: a page that runs GridCraft (as an iframe, or in its own document) opens workbooks
//! in it and stores what it saves instead of the browser downloading. The messages and the two
//! transports are `craft-web-host`'s (storytold/craft-libs), the same contract as the other Craft
//! apps' bridges, with the `gridcraft:` prefix. This module is GridCraft's part of it.
//!
//! - `?host=parent` (an `<iframe>`, such as a Nextcloud app) talks to the same-origin parent over
//!   `postMessage`; `data-host="page"` on the canvas (the page's own document, no iframe) uses
//!   DOM `CustomEvent`s on the canvas instead. `?host=parent` wins when both are present. With no
//!   parent, or a parent on another origin, there is no bridge: the normal app with downloads.
//! - `gridcraft:ready` once the app is listening; send a file now. GridCraft reads bytes, so it
//!   says `file: false` and a host sends `bytes`.
//! - `gridcraft:open` (from the host): `{ name, bytes }`. It opens like a workbook picked with
//!   File › Open or dropped on the window; a file over [`MAX_OPEN_BYTES`] is refused before it is
//!   copied.
//! - `gridcraft:save` (to the host): `{ name, saveAs, bytes, export }` for every file GridCraft
//!   would otherwise download. With `export: false`, the host stores the XLSX workbook; with
//!   `export: true`, it stores a separate file (such as a PDF) without replacing the workbook.
//!   `saveAs` remains `false`; it does not distinguish Save from Save As here.
//! - `gridcraft:dirty` whenever unsaved changes appear or go away, `gridcraft:failed` when the
//!   app couldn't start.
//!
//! In both host modes the page starts with an empty workbook instead of a sample, saves and PDF
//! exports are handed to the page rather than downloaded, and `?author=` names the user for new
//! notes and comments.

use std::cell::RefCell;
use std::rc::Rc;

use craft_web_host::web::{FileData, Host, Message};
use craft_web_host::{Mode, Outgoing, file_name, message_type};
use gridcraft_ui_egui::{Inbox, Services, SheetApp, UiConfig};
use wasm_bindgen::JsCast;
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::Closure;

use crate::host_save::{SaveMessage, sync_saved};
use crate::hostmode::open_name;

/// The app id in the host messages (`gridcraft:ready`).
const APP: &str = "gridcraft";

/// The largest workbook taken from the host page, refused before it is copied.
const MAX_OPEN_BYTES: u64 = 512 << 20;

/// The longest user name taken from `?author=`.
const MAX_AUTHOR_CHARS: usize = 200;

pub enum HostEvent {
    ConfigureUi(UiConfig),
    RequestSave,
    Command { command: String, args: serde_json::Value },
    SetAuthor { name: String, initials: Option<String> },
    SetVariables(serde_json::Value),
}

#[derive(Clone)]
pub struct Bridge {
    host: Rc<Host>,
    save_target: Rc<SaveTarget>,
    /// Names of the files handed to the host since the last frame.
    saved: Rc<RefCell<Vec<String>>>,
    queue: Rc<RefCell<Vec<HostEvent>>>,
    pending_open: Rc<RefCell<Option<(String, Vec<u8>)>>>,
    comment_tracker: Rc<RefCell<Option<(u64, usize, Option<(usize, i64)>)>>>,
}

impl Bridge {
    /// The bridge for this page, or `None` when GridCraft isn't hosted: no `?host=parent` and no
    /// `data-host="page"` on the canvas, an unframed `?host=parent` page (it stays the normal app
    /// with downloads), or a parent on another origin.
    pub fn detect(canvas: &web_sys::HtmlCanvasElement) -> Option<Self> {
        let host = Host::connect(APP, canvas)?;
        let save_target = match host.mode() {
            Mode::Parent => {
                // Host::connect already admitted only a same-origin parent. Keep that origin
                // as the postMessage target so later navigation can't receive workbook bytes.
                let window = web_sys::window()?;
                let parent = window.parent().ok().flatten()?;
                let origin = window.location().origin().ok()?;
                SaveTarget::Parent { parent, origin }
            }
            Mode::Page => SaveTarget::Page(canvas.clone()),
        };
        Some(Self {
            host: Rc::new(host),
            save_target: Rc::new(save_target),
            saved: Rc::default(),
            queue: Rc::new(RefCell::new(Vec::new())),
            pending_open: Rc::new(RefCell::new(None)),
            comment_tracker: Rc::new(RefCell::new(None)),
        })
    }

    pub fn take_pending_open(&self) -> Option<(String, Vec<u8>)> {
        self.pending_open.borrow_mut().take()
    }

    pub fn loading_name(&self) -> Option<String> {
        self.pending_open.borrow().as_ref().map(|(n, _)| n.clone())
    }

    /// Send saved and exported files to the host instead of downloading them, and hear files
    /// from it.
    pub fn connect(&self, services: &mut Services, inbox: Inbox, ctx: egui::Context, canvas: &web_sys::HtmlCanvasElement) {
        self.listen(inbox, ctx, canvas);
        let bridge = self.clone();
        services.download = Some(Box::new(move |name: &str, bytes: &[u8]| {
            if let Err(e) = bridge.post_save(name, bytes) {
                log::error!("couldn't hand {name} to the page: {e}");
            }
        }));
    }

    pub fn take_events(&self) -> Vec<HostEvent> {
        std::mem::take(&mut *self.queue.borrow_mut())
    }

    /// `?author=` & `?initials=`: the host's name for the user signs new notes and comments.
    pub fn set_author_and_initials(app: &mut SheetApp, author: &str, initials: Option<&str>) {
        let author: String = author.trim().chars().take(MAX_AUTHOR_CHARS).collect();
        if !author.is_empty() {
            app.session.prefs.user_name = author;
        }
        if let Some(init) = initials {
            let init: String = init.trim().chars().take(9).collect();
            if !init.is_empty() {
                app.session.prefs.user_initials = init;
            }
        }
    }

    pub fn post_ready(&self) {
        let _ = self.host.post_ready(env!("CARGO_PKG_VERSION"), false);
    }

    pub fn post_failed(&self, error: &str) {
        let _ = self.host.post_failed(error, None);
    }

    /// After each frame: a workbook handed to the host this frame counts as saved under the
    /// name it was saved as, and the host hears when unsaved changes appear or go away (the
    /// crate does not repeat a state it already reported).
    pub fn sync(&self, app: &mut SheetApp) {
        let saved = std::mem::take(&mut *self.saved.borrow_mut());
        sync_saved(&saved, app);
        self.host.post_dirty(app.session.documents().iter().any(|d| d.is_dirty()));
        self.sync_comments(app);
    }

    fn sync_comments(&self, app: &SheetApp) {
        let Some(doc) = app.session.active() else { return };
        let doc_id = doc.uid;
        let total: usize = doc.wb.sheets.iter().map(|s| s.comments.values().map(|c| 1 + c.replies.len()).sum::<usize>()).sum();
        let mut tracker = self.comment_tracker.borrow_mut();
        let state = match *tracker {
            Some((id, base, last)) if id == doc_id => (id, base, last),
            _ => (doc_id, total, None),
        };
        let added = total as i64 - state.1 as i64;
        if state.2 != Some((total, added)) {
            *tracker = Some((doc_id, state.1, Some((total, added))));
            let payload = serde_json::json!({
                "type": "gridcraft:comments-changed",
                "totalComments": total,
                "addedComments": added,
            });
            self.post_json("gridcraft:comments-changed", &payload);
        } else {
            *tracker = Some(state);
        }
    }

    pub fn post_json(&self, kind: &str, payload: &serde_json::Value) {
        if let Ok(s) = serde_json::to_string(payload)
            && let Ok(val) = js_sys::JSON::parse(&s)
        {
            match &*self.save_target {
                SaveTarget::Parent { parent, origin } => {
                    let _ = parent.post_message(&val, origin);
                }
                SaveTarget::Page(canvas) => {
                    let init = web_sys::CustomEventInit::new();
                    init.set_detail(&val);
                    if let Ok(ev) = web_sys::CustomEvent::new_with_event_init_dict(kind, &init) {
                        let _ = canvas.dispatch_event(&ev);
                    }
                }
            }
        }
    }

    fn post_save(&self, path: &str, bytes: &[u8]) -> Result<(), String> {
        let name = file_name(Some(path), "document");
        self.save_target.post(SaveMessage::new(&name, bytes)).map_err(|e| e.as_string().unwrap_or_else(|| format!("{e:?}")))?;
        self.saved.borrow_mut().push(name);
        Ok(())
    }

    fn listen(&self, _inbox: Inbox, ctx: egui::Context, canvas: &web_sys::HtmlCanvasElement) {
        let ctx_open = ctx.clone();
        let pending_open = self.pending_open.clone();
        self.host.listen(move |message| {
            if let Message::Open { name, data } = message
                && let Some(item) = validate_open(&name, &data)
            {
                *pending_open.borrow_mut() = Some(item);
                ctx_open.request_repaint();
            }
        });
        let Some(window) = web_sys::window() else { return };
        let expected_origin = window.location().origin().unwrap_or_default();
        let queue = self.queue.clone();
        let ctx_msg = ctx.clone();
        let on_message = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |ev: web_sys::MessageEvent| {
            if ev.origin() != expected_origin {
                return;
            }
            let data = ev.data();
            let Ok(kind_val) = js_sys::Reflect::get(&data, &"type".into()) else { return };
            let Some(kind) = kind_val.as_string() else { return };
            if !matches!(
                kind.as_str(),
                "gridcraft:configure-ui" | "gridcraft:request-save" | "gridcraft:command" | "gridcraft:set-author" | "gridcraft:set-variables"
            ) {
                return;
            }
            let Ok(json_str) = js_sys::JSON::stringify(&data) else { return };
            let Some(s) = json_str.as_string() else { return };
            let Ok(val) = serde_json::from_str::<serde_json::Value>(&s) else { return };
            if let Some(event) = parse_host_event(&kind, &val) {
                queue.borrow_mut().push(event);
                ctx_msg.request_repaint();
            }
        });
        let _ = window.add_event_listener_with_callback("message", on_message.as_ref().unchecked_ref());
        on_message.forget();

        for kind in ["gridcraft:configure-ui", "gridcraft:request-save", "gridcraft:command", "gridcraft:set-author", "gridcraft:set-variables"] {
            let queue = self.queue.clone();
            let ctx_ev = ctx.clone();
            let k = kind.to_string();
            let cb = Closure::<dyn FnMut(web_sys::CustomEvent)>::new(move |ev: web_sys::CustomEvent| {
                let Ok(json_str) = js_sys::JSON::stringify(&ev.detail()) else { return };
                let val = json_str.as_string().and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok()).unwrap_or_default();
                if let Some(event) = parse_host_event(&k, &val) {
                    queue.borrow_mut().push(event);
                    ctx_ev.request_repaint();
                }
            });
            let _ = canvas.add_event_listener_with_callback(kind, cb.as_ref().unchecked_ref());
            cb.forget();
        }
    }
}

fn parse_host_event(kind: &str, val: &serde_json::Value) -> Option<HostEvent> {
    match kind {
        "gridcraft:configure-ui" => {
            let cfg_val = val.get("config").unwrap_or(val);
            let cfg = serde_json::from_value::<UiConfig>(cfg_val.clone()).ok()?;
            Some(HostEvent::ConfigureUi(cfg))
        }
        "gridcraft:request-save" => Some(HostEvent::RequestSave),
        "gridcraft:command" => {
            let command = val.get("command").and_then(|v| v.as_str())?.to_string();
            let args = val.get("args").cloned().unwrap_or_else(|| serde_json::json!({}));
            Some(HostEvent::Command { command, args })
        }
        "gridcraft:set-author" => {
            let name = val.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let initials = val.get("initials").and_then(|v| v.as_str()).map(str::to_string);
            Some(HostEvent::SetAuthor { name, initials })
        }
        "gridcraft:set-variables" => Some(HostEvent::SetVariables(val.clone())),
        _ => None,
    }
}

/// A save-only adapter: the pinned host crate's `post_save` cannot add app-specific fields.
/// All other messages and transport detection still go through `Host`.
enum SaveTarget {
    Parent { parent: web_sys::Window, origin: String },
    Page(web_sys::HtmlCanvasElement),
}

impl SaveTarget {
    fn post(&self, save: SaveMessage<'_>) -> Result<(), JsValue> {
        let buffer = js_sys::Uint8Array::from(save.bytes).buffer();
        let kind = message_type(APP, Outgoing::Save.kind());
        let payload = js_sys::Object::new();
        let set = |key, value: JsValue| js_sys::Reflect::set(&payload, &JsValue::from_str(key), &value);
        set("name", save.name.into())?;
        set("bytes", buffer.clone().into())?;
        set("saveAs", JsValue::FALSE)?;
        set("export", JsValue::from_bool(save.export))?;
        match self {
            Self::Parent { parent, origin } => {
                set("type", kind.as_str().into())?;
                parent.post_message_with_transfer(&payload, origin, &js_sys::Array::of1(&buffer))
            }
            Self::Page(canvas) => {
                let init = web_sys::CustomEventInit::new();
                init.set_detail(&payload.into());
                let event = web_sys::CustomEvent::new_with_event_init_dict(&kind, &init)?;
                canvas.dispatch_event(&event).map(|_| ())
            }
        }
    }
}

/// The file an open message carries, pushed onto the inbox for the next frame, like a dropped
/// file. A host's file is untrusted input: an oversized one is refused before it is copied into
/// the app's memory (the data's own length, not the host's claim).
fn validate_open(name: &str, data: &FileData) -> Option<(String, Vec<u8>)> {
    let FileData::Bytes(array) = data else {
        log::warn!("host file {name} came as a File; GridCraft reads bytes only; not opened");
        return None;
    };
    if data.size() > MAX_OPEN_BYTES as f64 {
        log::warn!("host file is {} bytes, over the {} MiB host open limit; not opened", data.size(), MAX_OPEN_BYTES >> 20);
        return None;
    }
    Some((open_name(name), array.to_vec()))
}
