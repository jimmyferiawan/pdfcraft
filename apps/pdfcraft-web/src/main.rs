//! PdfCraft in the browser. Build: `cd apps/pdfcraft-web && trunk build --release`
//! (trunk generates the JS loader; no handwritten JS — plan/execution-plan.md §1).

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

#[cfg(any(target_arch = "wasm32", test))]
mod api;

#[cfg(target_arch = "wasm32")]
fn main() {
    use pdfcraft_ui_egui::PdfCraftApp;

    let options = eframe::WebOptions { renderer: eframe::Renderer::Glow, ..Default::default() };
    wasm_bindgen_futures::spawn_local(async move {
        let Some(canvas) = app_canvas() else { return };
        let started = eframe::WebRunner::new()
            .start(
                canvas,
                options,
                Box::new(|cc| {
                    let mut app = PdfCraftApp::new();
                    app.ui_config = pdfcraft_ui_egui::UiConfig::from_query_str(
                        &web_sys::window().and_then(|w| w.location().search().ok()).unwrap_or_default(),
                    );
                    // "printcraft": settings saved under the app's former name, PrintCraft.
                    if let Some(json) = cc.storage.and_then(|s| s.get_string("pdfcraft").or_else(|| s.get_string("printcraft"))) {
                        app.restore(&json);
                    }
                    // `?file=<url>` opens a PDF from a URL (same-origin or CORS-enabled).
                    if let Some(url) = query_param("file") {
                        let inbox = app.startup_inbox.clone();
                        let failed = app.failed_inbox.clone();
                        let ctx = cc.egui_ctx.clone();
                        wasm_bindgen_futures::spawn_local(async move {
                            let name = url.rsplit('/').next().unwrap_or("document.pdf").split('?').next().unwrap_or("document.pdf").to_string();
                            match fetch_bytes(&url).await {
                                Ok(bytes) => {
                                    if let Ok(mut q) = inbox.lock() {
                                        q.push((name, bytes));
                                    }
                                }
                                Err(e) => {
                                    eframe::web_sys::console::error_1(&format!("PdfCraft: could not fetch {url}: {e}").into());
                                    // Shown in the app too, not only in the console (#173).
                                    if let Ok(mut q) = failed.lock() {
                                        q.push((name, e));
                                    }
                                }
                            }
                            ctx.request_repaint();
                        });
                    }
                    // eframe never raises a close request on a browser reload or tab close, so `guard_quit` never
                    // prompts; ask the browser to confirm instead while a document has unsaved work or an OCR review is open (#812).
                    warn_before_unload(app.unsaved_flag.clone());
                    // Host modes (`host` below, over `craft-web-host`): `?host=parent`, a
                    // same-origin page embedding PdfCraft in an iframe (such as the Nextcloud
                    // app), or `data-host="page"` on the canvas, a host that runs the module in
                    // its own document.
                    let bridge_for_shell = app_canvas().as_ref().and_then(host::Bridge::connect);
                    if let Some(bridge) = &bridge_for_shell {
                        if let Some(author) = app.ui_config.author_name.clone()
                            && app.comment_prefs.author == "Guest"
                        {
                            app.comment_prefs.author = author.trim().chars().take(200).collect();
                        }
                        if let Some(initials) = app.ui_config.author_initials.clone() {
                            app.comment_prefs.initials = initials.trim().chars().take(9).collect();
                        }
                        if let Some(canvas) = app_canvas() {
                            bridge.listen(app.startup_inbox.clone(), cc.egui_ctx.clone(), &canvas);
                        }
                        app.host_save = Some(bridge.save_fn());
                        app.host_dirty = Some(bridge.dirty_fn());
                        bridge.post_ready();
                    } else if query_param("host").as_deref() == Some("parent") {
                        eframe::web_sys::console::warn_1(
                            &"PdfCraft: ?host=parent needs a framing page on the same origin; saves download instead".into(),
                        );
                    } else {
                        if let Some(author) = app.ui_config.author_name.clone()
                            && app.comment_prefs.author == "Guest"
                        {
                            app.comment_prefs.author = author.trim().chars().take(200).collect();
                        }
                        if let Some(initials) = app.ui_config.author_initials.clone() {
                            app.comment_prefs.initials = initials.trim().chars().take(9).collect();
                        }
                    }
                    // `?control`: `window.pdfcraft`, the page's command API (`api`). Opt-in: the control
                    // channel keeps the accessibility tree of every frame.
                    if query_param("control").is_some() {
                        api::install(app.attach_control(&cc.egui_ctx));
                    }
                    Ok(Box::new(WebShell { app, bridge: bridge_for_shell, batch_job: None, opening_now: None }))
                }),
            )
            .await;
        if let Err(e) = started {
            eframe::web_sys::console::error_1(&e);
            if let Some(bridge) = app_canvas().as_ref().and_then(host::Bridge::connect) {
                bridge.post_failed(&e.as_string().unwrap_or_else(|| format!("{e:?}")));
            }
        }
    });
}

#[cfg(target_arch = "wasm32")]
fn warn_before_unload(unsaved: std::sync::Arc<std::sync::atomic::AtomicBool>) {
    use eframe::wasm_bindgen::{JsCast, closure::Closure};
    let Some(window) = web_sys::window() else { return };
    let handler = Closure::<dyn FnMut(web_sys::Event)>::new(move |event: web_sys::Event| {
        if unsaved.load(std::sync::atomic::Ordering::Relaxed) {
            event.prevent_default();
        }
    });
    if window.add_event_listener_with_callback("beforeunload", handler.as_ref().unchecked_ref()).is_ok() {
        handler.forget();
    }
}

#[cfg(target_arch = "wasm32")]
fn query_param(key: &str) -> Option<String> {
    let search = web_sys::window()?.location().search().ok()?;
    web_sys::UrlSearchParams::new_with_str(&search).ok()?.get(key)
}

#[cfg(target_arch = "wasm32")]
async fn fetch_bytes(url: &str) -> Result<Vec<u8>, String> {
    use eframe::wasm_bindgen::JsCast;
    let window = web_sys::window().ok_or("no window")?;
    let resp = wasm_bindgen_futures::JsFuture::from(window.fetch_with_str(url)).await.map_err(|e| format!("{e:?}"))?;
    let resp: web_sys::Response = resp.dyn_into().map_err(|_| "not a response")?;
    if !resp.ok() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let buf = wasm_bindgen_futures::JsFuture::from(resp.array_buffer().map_err(|e| format!("{e:?}"))?).await.map_err(|e| format!("{e:?}"))?;
    Ok(js_sys::Uint8Array::new(&buf).to_vec())
}

/// The app's canvas: the one element `index.html` and every embedding page must provide, with
/// the id the app looks up.
#[cfg(target_arch = "wasm32")]
fn app_canvas() -> Option<web_sys::HtmlCanvasElement> {
    use eframe::wasm_bindgen::JsCast;
    web_sys::window()?.document()?.get_element_by_id("pdfcraft").and_then(|e| e.dyn_into::<web_sys::HtmlCanvasElement>().ok())
}

/// Host modes: how the page embedding PdfCraft passes files in and takes saves back. The messages
/// and the two transports are `craft-web-host`'s (storytold/craft-libs), the same contract as the
/// other Craft apps' bridges, with the `pdfcraft:` prefix. This module is PdfCraft's part of it.
///
/// - `?host=parent` is the `postMessage` bridge for a same-origin page that embeds PdfCraft in an
///   iframe (such as the Nextcloud app). With a parent on another origin there is no bridge: the
///   app runs as if unframed and saves download (#2167). `data-host="page"` on the app's canvas
///   is for a host that loads the module into its own document, with no iframe: the same messages
///   travel as DOM `CustomEvent`s on that canvas. `?host=parent` wins when both are present.
/// - `pdfcraft:ready` once the app is listening; send files now. PdfCraft reads bytes, so it
///   says `file: false` and a host sends `bytes`.
/// - `pdfcraft:open` (from the host): `{ name, bytes }` holding a PDF. It opens in a tab, like a
///   `?file=` URL; a file over [`host::MAX_OPEN_BYTES`] is refused before it is copied.
/// - `pdfcraft:save` (to the host): `{ name, saveAs, bytes }` when the user saves. The host stores
///   the file (and reports its own errors).
/// - `pdfcraft:dirty` whenever unsaved work appears or goes away, `pdfcraft:failed` when the app
///   couldn't start.
#[cfg(target_arch = "wasm32")]
struct WebShell {
    app: pdfcraft_ui_egui::PdfCraftApp,
    bridge: Option<host::Bridge>,
    batch_job: Option<host::BatchJob>,
    opening_now: Option<(String, Vec<u8>)>,
}

#[cfg(target_arch = "wasm32")]
impl eframe::App for WebShell {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.app.raw_input_hook(ctx, raw);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.app.save(storage);
    }

    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let mut opened_name: Option<String> = None;
        if let Some((name, bytes)) = self.opening_now.take() {
            opened_name = Some(name.clone());
            if let Ok(mut q) = self.app.startup_inbox.lock() {
                q.push((name, bytes));
            }
        } else if let Some(bridge) = &self.bridge
            && let Some((name, bytes)) = bridge.take_pending_open()
        {
            bridge.post_json("pdfcraft:opening", &serde_json::json!({ "type": "pdfcraft:opening", "name": name }));
            self.opening_now = Some((name, bytes));
            ctx.request_repaint();
        }
        if let Some(bridge) = &self.bridge {
            for ev in bridge.take_events() {
                match ev {
                    host::HostEvent::ConfigureUi(cfg) => {
                        if let Some(name) = &cfg.author_name {
                            let author: String = name.trim().chars().take(200).collect();
                            if !author.is_empty() {
                                self.app.comment_prefs.author = author;
                            }
                        }
                        if let Some(init) = &cfg.author_initials {
                            self.app.comment_prefs.initials = init.trim().chars().take(9).collect();
                        }
                        self.app.ui_config = cfg;
                    }
                    host::HostEvent::RequestSave => {
                        self.app.execute("file.save");
                    }
                    host::HostEvent::Command { command } => {
                        self.app.execute(&command);
                    }
                    host::HostEvent::SetAuthor { name, initials } => {
                        let author: String = name.trim().chars().take(200).collect();
                        if !author.is_empty() {
                            self.app.comment_prefs.author = author;
                        }
                        if let Some(init) = initials {
                            self.app.comment_prefs.initials = init.trim().chars().take(9).collect();
                        }
                    }
                    host::HostEvent::GetLastStamp => {
                        let placement = if self.app.ui_config.lock_single_file {
                            None
                        } else {
                            self.app.last_stamp.clone()
                        };
                        bridge.post_json(
                            "pdfcraft:stamp-placement",
                            &serde_json::json!({ "placement": placement }),
                        );
                    }
                    host::HostEvent::BatchStamp { documents, placement } => {
                        if self.app.ui_config.lock_single_file {
                            bridge.post_json(
                                "pdfcraft:batch-error",
                                &serde_json::json!({ "error": "batch-stamp is disabled in lock_single_file mode" }),
                            );
                        } else if documents.len() > self.app.ui_config.max_batch_files {
                            bridge.post_json(
                                "pdfcraft:batch-error",
                                &serde_json::json!({ "error": format!("too many files (max {})", self.app.ui_config.max_batch_files) }),
                            );
                        } else {
                            let total_bytes: u64 = documents.iter().map(|d| d.bytes.len() as u64).sum();
                            let oversized = documents.iter().find(|d| d.bytes.len() as u64 > self.app.ui_config.max_file_bytes);
                            if let Some(bad) = oversized {
                                bridge.post_json(
                                    "pdfcraft:batch-error",
                                    &serde_json::json!({ "error": format!("{} exceeds max file size", bad.name) }),
                                );
                            } else if total_bytes > self.app.ui_config.max_batch_total_bytes {
                                bridge.post_json(
                                    "pdfcraft:batch-error",
                                    &serde_json::json!({ "error": "total batch size exceeds limit" }),
                                );
                            } else {
                                self.batch_job = Some(host::BatchJob::new(documents, placement));
                                ctx.request_repaint();
                            }
                        }
                    }
                }
            }
            if let Some(job) = &mut self.batch_job {
                let done = job.step(bridge);
                if done {
                    let results = std::mem::take(&mut job.results);
                    bridge.post_batch_done(results);
                    self.batch_job = None;
                } else {
                    ctx.request_repaint();
                }
            }
        }
        self.app.logic(ctx, frame);
        if let Some(bridge) = &self.bridge {
            if let Some(name) = opened_name {
                bridge.post_json("pdfcraft:opened", &serde_json::json!({ "type": "pdfcraft:opened", "name": name }));
            }
            bridge.sync_comments(&self.app);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.app.ui(ui, frame);
        let loading = self.opening_now.as_ref().map(|(n, _)| n.clone()).or_else(|| self.bridge.as_ref()?.loading_name());
        if let Some(name) = loading {
            egui::Area::new(egui::Id::NULL.with("host_open_loading"))
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .order(egui::Order::Foreground)
                .show(ui.ctx(), |ui| {
                    egui::Frame::popup(ui.style()).inner_margin(16.0).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(format!("Opening {name}…"));
                        });
                    });
                });
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod host {
    use std::cell::RefCell;
    use std::rc::Rc;

    use craft_web_host::web::{FileData, Host, Message};
    use eframe::wasm_bindgen::JsCast;
    use eframe::wasm_bindgen::closure::Closure;
    use pdfcraft_ui_egui::UiConfig;
    use pdfcraft_ui_egui::batch_stamp::{StampPlacementConfig, apply_stamp_to_pdf_bytes};

    /// The app id in the host messages (`pdfcraft:ready`).
    const APP: &str = "pdfcraft";

    /// The name a file gets when the host sent none (the crate says `document` for a blank name).
    const DEFAULT_NAME: &str = "document.pdf";

    /// The largest file the host may hand over to open, checked before it is copied (the app's own readers have their own limits).
    const MAX_OPEN_BYTES: u64 = 512 << 20;

    pub struct BatchDoc {
        pub id: String,
        pub name: String,
        pub bytes: Vec<u8>,
    }

    pub struct BatchResult {
        pub id: String,
        pub name: String,
        pub bytes: Vec<u8>,
        pub error: Option<String>,
    }

    pub struct BatchJob {
        documents: Vec<BatchDoc>,
        placement: StampPlacementConfig,
        next: usize,
        pub results: Vec<BatchResult>,
    }

    impl BatchJob {
        pub fn new(documents: Vec<BatchDoc>, placement: StampPlacementConfig) -> Self {
            let cap = documents.len();
            Self { documents, placement, next: 0, results: Vec::with_capacity(cap) }
        }

        pub fn step(&mut self, bridge: &Bridge) -> bool {
            let total = self.documents.len();
            if self.next >= total {
                return true;
            }
            let doc = &mut self.documents[self.next];
            let id = doc.id.clone();
            let name = doc.name.clone();
            let input = std::mem::take(&mut doc.bytes);
            match apply_stamp_to_pdf_bytes(&input, &self.placement) {
                Ok(bytes) => self.results.push(BatchResult { id: id.clone(), name, bytes, error: None }),
                Err(e) => self.results.push(BatchResult { id: id.clone(), name, bytes: Vec::new(), error: Some(e.to_string()) }),
            }
            self.next += 1;
            bridge.post_json("pdfcraft:batch-progress", &serde_json::json!({ "current": self.next, "total": total, "id": id }));
            self.next >= total
        }
    }

    pub enum HostEvent {
        ConfigureUi(UiConfig),
        RequestSave,
        Command { command: String },
        SetAuthor { name: String, initials: Option<String> },
        GetLastStamp,
        BatchStamp { documents: Vec<BatchDoc>, placement: StampPlacementConfig },
    }

    #[derive(Clone)]
    pub struct Bridge {
        host: Rc<Host>,
        queue: Rc<RefCell<Vec<HostEvent>>>,
        canvas: web_sys::HtmlCanvasElement,
        pending_open: Rc<RefCell<Option<(String, Vec<u8>)>>>,
        comment_tracker: Rc<RefCell<Option<(u64, usize, Option<(usize, i64)>)>>>,
    }

    impl Bridge {
        /// The bridge for this page, or `None` when PdfCraft isn't hosted: no `?host=parent` and
        /// no `data-host="page"` on the canvas, an unframed `?host=parent` page, or a parent on
        /// another origin (messages only go to this origin, so the browser would drop every save
        /// without an error while the document showed as saved, #2167).
        pub fn connect(canvas: &web_sys::HtmlCanvasElement) -> Option<Self> {
            Some(Self {
                host: Rc::new(Host::connect(APP, canvas)?),
                queue: Rc::new(RefCell::new(Vec::new())),
                canvas: canvas.clone(),
                pending_open: Rc::new(RefCell::new(None)),
                comment_tracker: Rc::new(RefCell::new(None)),
            })
        }

        pub fn sync_comments(&self, app: &pdfcraft_ui_egui::PdfCraftApp) {
            let Some((_, doc_id)) = app.active_ids() else { return };
            let Some(doc) = app.session.get(doc_id) else { return };
            let total = doc.info.annotations.len();
            let raw_id = doc_id.0;
            let mut tracker = self.comment_tracker.borrow_mut();
            let state = match *tracker {
                Some((id, base, last)) if id == raw_id => (id, base, last),
                _ => (raw_id, total, None),
            };
            let added = total as i64 - state.1 as i64;
            if state.2 != Some((total, added)) {
                *tracker = Some((raw_id, state.1, Some((total, added))));
                self.post_json(
                    "pdfcraft:comments-changed",
                    &serde_json::json!({ "totalComments": total, "addedComments": added }),
                );
            } else {
                *tracker = Some(state);
            }
        }

        pub fn take_pending_open(&self) -> Option<(String, Vec<u8>)> {
            self.pending_open.borrow_mut().take()
        }

        pub fn loading_name(&self) -> Option<String> {
            self.pending_open.borrow().as_ref().map(|(n, _)| n.clone())
        }

        pub fn take_events(&self) -> Vec<HostEvent> {
            std::mem::take(&mut *self.queue.borrow_mut())
        }

        pub fn post_ready(&self) {
            let _ = self.host.post_ready(env!("CARGO_PKG_VERSION"), false);
        }

        /// The app couldn't start (no WebGL, for example): let the host say so.
        pub fn post_failed(&self, error: &str) {
            let _ = self.host.post_failed(error, None);
        }

        pub fn post_json(&self, kind: &str, payload: &serde_json::Value) {
            let Ok(obj) = serde_json::to_string(payload).map(|s| js_sys::JSON::parse(&s)) else { return };
            let Ok(val) = obj else { return };
            let _ = js_sys::Reflect::set(&val, &"type".into(), &kind.into());
            if let Some(window) = web_sys::window()
                && let Ok(Some(parent)) = window.parent()
                && !std::ptr::eq(&window, &parent)
                && let Ok(origin) = window.location().origin()
            {
                let _ = parent.post_message(&val, &origin);
                return;
            }
            let init = web_sys::CustomEventInit::new();
            init.set_detail(&val);
            if let Ok(ev) = web_sys::CustomEvent::new_with_event_init_dict(kind, &init) {
                let _ = self.canvas.dispatch_event(&ev);
            }
        }

        pub fn post_batch_done(&self, results: Vec<BatchResult>) {
            let arr = js_sys::Array::new();
            let transfers = js_sys::Array::new();
            for r in results {
                let item = js_sys::Object::new();
                let _ = js_sys::Reflect::set(&item, &"id".into(), &r.id.into());
                let _ = js_sys::Reflect::set(&item, &"name".into(), &r.name.into());
                let u8arr = js_sys::Uint8Array::from(r.bytes.as_slice());
                let buf = u8arr.buffer();
                transfers.push(&buf);
                let _ = js_sys::Reflect::set(&item, &"bytes".into(), &u8arr.into());
                if let Some(err) = r.error {
                    let _ = js_sys::Reflect::set(&item, &"error".into(), &err.into());
                }
                arr.push(&item);
            }
            let payload = js_sys::Object::new();
            let _ = js_sys::Reflect::set(&payload, &"type".into(), &"pdfcraft:batch-stamp-done".into());
            let _ = js_sys::Reflect::set(&payload, &"results".into(), &arr.into());
            if let Some(window) = web_sys::window()
                && let Ok(Some(parent)) = window.parent()
                && !std::ptr::eq(&window, &parent)
                && let Ok(origin) = window.location().origin()
            {
                let _ = parent.post_message_with_transfer(&payload, &origin, &transfers);
                return;
            }
            let init = web_sys::CustomEventInit::new();
            init.set_detail(&payload.into());
            if let Ok(ev) = web_sys::CustomEvent::new_with_event_init_dict("pdfcraft:batch-stamp-done", &init) {
                let _ = self.canvas.dispatch_event(&ev);
            }
        }

        /// Hear `pdfcraft:open` and extended host messages.
        pub fn listen(&self, _inbox: pdfcraft_ui_egui::Inbox, ctx: egui::Context, canvas: &web_sys::HtmlCanvasElement) {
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
                let Ok(kind_js) = js_sys::Reflect::get(&data, &"type".into()) else { return };
                let Some(kind) = kind_js.as_string() else { return };
                if let Some(event) = parse_host_event(&kind, &data) {
                    queue.borrow_mut().push(event);
                    ctx_msg.request_repaint();
                }
            });
            let _ = window.add_event_listener_with_callback("message", on_message.as_ref().unchecked_ref());
            on_message.forget();

            for kind in [
                "pdfcraft:configure-ui",
                "pdfcraft:request-save",
                "pdfcraft:command",
                "pdfcraft:set-author",
                "pdfcraft:get-last-stamp",
                "pdfcraft:batch-stamp",
            ] {
                let queue = self.queue.clone();
                let ctx_ev = ctx.clone();
                let k = kind.to_string();
                let cb = Closure::<dyn FnMut(web_sys::CustomEvent)>::new(move |ev: web_sys::CustomEvent| {
                    if let Some(event) = parse_host_event(&k, &ev.detail()) {
                        queue.borrow_mut().push(event);
                        ctx_ev.request_repaint();
                    }
                });
                let _ = canvas.add_event_listener_with_callback(kind, cb.as_ref().unchecked_ref());
                cb.forget();
            }
        }

        pub fn save_fn(&self) -> pdfcraft_ui_egui::HostSaveFn {
            let host = self.host.clone();
            Box::new(move |name: &str, bytes: &[u8], save_as: bool| host.post_save(name, bytes, None, save_as))
        }

        pub fn dirty_fn(&self) -> pdfcraft_ui_egui::HostDirtyFn {
            let host = self.host.clone();
            // A host starts out clean: the first report is a change only when it is dirty.
            let mut last = false;
            Box::new(move |dirty: bool| {
                if dirty != last {
                    last = dirty;
                    host.post_dirty(dirty);
                }
            })
        }
    }

    fn parse_host_event(kind: &str, data: &eframe::wasm_bindgen::JsValue) -> Option<HostEvent> {
        match kind {
            "pdfcraft:configure-ui" => {
                let s = js_sys::JSON::stringify(data).ok()?.as_string()?;
                let val: serde_json::Value = serde_json::from_str(&s).ok()?;
                let cfg_val = val.get("config").unwrap_or(&val);
                let cfg = serde_json::from_value::<UiConfig>(cfg_val.clone()).ok()?;
                Some(HostEvent::ConfigureUi(cfg))
            }
            "pdfcraft:request-save" => Some(HostEvent::RequestSave),
            "pdfcraft:command" => {
                let cmd = js_sys::Reflect::get(data, &"command".into()).ok()?.as_string()?;
                Some(HostEvent::Command { command: cmd })
            }
            "pdfcraft:set-author" => {
                let name = js_sys::Reflect::get(data, &"name".into()).ok().and_then(|v| v.as_string()).unwrap_or_default();
                let initials = js_sys::Reflect::get(data, &"initials".into()).ok().and_then(|v| v.as_string());
                Some(HostEvent::SetAuthor { name, initials })
            }
            "pdfcraft:get-last-stamp" => Some(HostEvent::GetLastStamp),
            "pdfcraft:batch-stamp" => {
                let placement_js = js_sys::Reflect::get(data, &"placement".into()).ok()?;
                let placement_str = js_sys::JSON::stringify(&placement_js).ok()?.as_string()?;
                let placement: StampPlacementConfig = serde_json::from_str(&placement_str).ok()?;
                let docs_js = js_sys::Reflect::get(data, &"documents".into()).ok()?;
                let docs_arr = js_sys::Array::from(&docs_js);
                let mut documents = Vec::with_capacity(docs_arr.length() as usize);
                for item in docs_arr.iter() {
                    let id = js_sys::Reflect::get(&item, &"id".into()).ok().and_then(|v| v.as_string()).unwrap_or_default();
                    let name = js_sys::Reflect::get(&item, &"name".into()).ok().and_then(|v| v.as_string()).unwrap_or_else(|| "document.pdf".into());
                    let bytes_js = js_sys::Reflect::get(&item, &"bytes".into()).ok()?;
                    let u8arr = js_sys::Uint8Array::new(&bytes_js);
                    let bytes = u8arr.to_vec();
                    documents.push(BatchDoc { id, name, bytes });
                }
                Some(HostEvent::BatchStamp { documents, placement })
            }
            _ => None,
        }
    }

    /// The `pdfcraft:open` payload, `{ name, bytes }` where `bytes` holds a PDF: queue it like a
    /// `?file=` download and wake the app. The crate has cleaned the name (and cut it to 255
    /// characters); a blank one comes as `document` and becomes `document.pdf`.
    fn validate_open(name: &str, data: &FileData) -> Option<(String, Vec<u8>)> {
        let name = if name == "document" { DEFAULT_NAME } else { name }.to_string();
        let FileData::Bytes(view) = data else {
            eframe::web_sys::console::warn_1(&format!("PdfCraft: host file {name} came as a File; PdfCraft reads bytes only; not opened").into());
            return None;
        };
        // A file from the host is untrusted input: refuse an oversized one before copying it into the app's memory.
        if data.size() > MAX_OPEN_BYTES as f64 {
            eframe::web_sys::console::warn_1(
                &format!("PdfCraft: host file is {} bytes, over the {} MiB host open limit; not opened", data.size(), MAX_OPEN_BYTES >> 20).into(),
            );
            return None;
        }
        Some((name, view.to_vec()))
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    eprintln!("pdfcraft-web targets wasm32: run `trunk serve` or `trunk build --release` in apps/pdfcraft-web");
}
