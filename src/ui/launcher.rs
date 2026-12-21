use gpui_kit::component::ActiveTheme;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Entity, IntoElement, KeyDownEvent, Render, ScrollHandle, Window, div, px, size,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Instant;

use crate::config::{
    MAX_RESULTS, RESULT_HEIGHT, ROW_HEIGHT, SEARCH_DEBOUNCE, VISIBLE_RESULTS, WINDOW_WIDTH,
};
use crate::error::AppError;
use crate::index::{self, Index, Snapshot};
use crate::providers::apps::AppProvider;
use crate::providers::frecency::FrecencyStore;
use crate::providers::{Action, Item, ItemId, Provider, Query};
use crate::search;
use crate::ui::results::render_results;

struct SearchRequest {
    query: String,
    snapshot: Arc<Snapshot>,
    apps: Arc<AppProvider>,
    frecency: Arc<FrecencyStore>,
    generation: u64,
    current_generation: Arc<AtomicU64>,
}

struct SearchResponse {
    query: String,
    results: Vec<Item>,
}

/// Search bar view for the launcher window
pub struct Launcher {
    input: Entity<InputState>,
    index: Arc<Index>,
    index_generation: u64,
    apps: Arc<AppProvider>,
    frecency: Arc<FrecencyStore>,
    results: Vec<Item>,
    selected: usize,
    search_tx: mpsc::Sender<SearchRequest>,
    search_rx: mpsc::Receiver<SearchResponse>,
    pending_search: bool,
    search_due_at: Option<Instant>,
    last_window_height: f32,
    visible: bool,
    scroll_handle: ScrollHandle,
    search_generation: Arc<AtomicU64>,
}

impl std::fmt::Debug for Launcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Launcher")
            .field("visible", &self.visible)
            .field("results", &self.results.len())
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}

impl Launcher {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search apps and files..."));
        input.update(cx, |state, cx| state.focus(window, cx));

        // Closing the window only hides it: Discover keeps running in the
        // background so the global hotkey always works
        let entity = cx.entity();
        window.on_window_should_close(cx, move |window, cx| {
            entity.update(cx, |launcher, _| launcher.visible = false);
            #[cfg(target_os = "windows")]
            crate::app::hide_window(window);
            #[cfg(not(target_os = "windows"))]
            {
                let _ = window;
                cx.hide();
            }
            false
        });

        let index = Arc::new(Index::new());
        index::spawn_indexer(Arc::clone(&index));

        let (search_tx, search_rx_worker) = mpsc::channel::<SearchRequest>();
        let (result_tx, result_rx) = mpsc::channel::<SearchResponse>();
        std::thread::spawn(move || run_search_worker(search_rx_worker, result_tx));

        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.focus_input(window, cx);
            }
        })
        .detach();

        cx.subscribe(&input, |this, _input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.on_query_change(cx);
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(16))
                    .await;
                let Some(this) = this.upgrade() else {
                    break;
                };
                this.update(cx, |this, cx| {
                    let generation = this.index.generation();
                    let index_changed = generation != this.index_generation;
                    if index_changed {
                        this.index_generation = generation;
                    }

                    let latest_response = this.search_rx.try_recv().ok();

                    let mut should_notify = false;
                    if index_changed {
                        let has_query = !this.input.read(cx).value().trim().is_empty();
                        if has_query {
                            this.search_due_at = Some(Instant::now());
                        }
                        should_notify = true;
                    }
                    if this.search_due_at.is_some_and(|due| Instant::now() >= due) {
                        this.search_due_at = None;
                        this.queue_search(cx);
                    }
                    if let Some(response) = latest_response {
                        let current_query = this.input.read(cx).value().as_ref().trim().to_owned();
                        if current_query.is_empty() {
                            this.results = Vec::new();
                            this.selected = 0;
                        } else if response.query == current_query {
                            this.results = response.results;
                            this.selected = 0;
                            this.scroll_handle.scroll_to_item(0);
                        }
                        this.pending_search = false;
                        should_notify = true;
                    }
                    if should_notify {
                        cx.notify();
                    }
                });
            }
        })
        .detach();

        let apps = Arc::new(AppProvider::load());
        let frecency = Arc::new(FrecencyStore::load());

        Self {
            input,
            index,
            index_generation: 0,
            apps,
            frecency,
            results: Vec::new(),
            selected: 0,
            search_tx,
            search_rx: result_rx,
            pending_search: false,
            search_due_at: None,
            last_window_height: ROW_HEIGHT,
            visible: false,
            scroll_handle: ScrollHandle::new(),
            search_generation: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
    }

    pub fn toggle_visible(&mut self) -> bool {
        self.visible = !self.visible;
        self.visible
    }

    pub(crate) fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |state, cx| state.focus(window, cx));
    }

    pub(crate) fn move_selection(&mut self, delta: isize) {
        if self.results.is_empty() {
            self.selected = 0;
            return;
        }
        let len = self.results.len() as isize;
        let next = (self.selected as isize + delta).rem_euclid(len);
        self.selected = next as usize;
        self.scroll_handle.scroll_to_item(self.selected);
    }

    pub(crate) fn select(&mut self, index: usize) {
        if index < self.results.len() {
            self.selected = index;
            self.scroll_handle.scroll_to_item(index);
        }
    }

    pub(crate) fn selected_item(&self) -> Option<&Item> {
        self.results.get(self.selected)
    }

    pub(crate) fn record_launch(&mut self, id: &ItemId) {
        let frecency = Arc::make_mut(&mut self.frecency);
        frecency.record_launch(&id.0);
        frecency.save();
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut App) {
        self.select(index);
        let Some(item) = self.selected_item().cloned() else {
            return;
        };
        self.record_launch(&item.id);
        open_item(&item);

        // Consume the query: the launcher starts fresh next time it is shown
        self.input.update(cx, |state, cx| {
            state.set_value("", window, cx);
        });
        self.results.clear();
        self.selected = 0;

        self.hide(window);
    }

    fn reveal_selected(&mut self) {
        let Some(item) = self.selected_item() else {
            return;
        };
        if let Some(Action::RevealInFolder(path)) = item
            .actions
            .iter()
            .find(|action| matches!(action, Action::RevealInFolder(_)))
        {
            reveal_in_folder(path);
        }
    }

    fn hide(&mut self, window: &mut Window) {
        self.visible = false;
        #[cfg(target_os = "windows")]
        crate::app::hide_window(window);
        #[cfg(not(target_os = "windows"))]
        let _ = window;
    }

    fn on_query_change(&mut self, cx: &mut Context<Self>) {
        // Cancel in-flight scans immediately; the debounced request starts the next one
        self.search_generation.fetch_add(1, Ordering::Relaxed);
        let query = self.input.read(cx).value().as_ref().trim().to_owned();
        if query.is_empty() {
            self.results = Vec::new();
            self.selected = 0;
            self.pending_search = false;
            self.search_due_at = None;
            cx.notify();
            return;
        }
        // Debounce rapid typing; keeps UI responsive and avoids redundant scans
        self.search_due_at = Some(Instant::now() + SEARCH_DEBOUNCE);
    }

    fn queue_search(&mut self, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value().as_ref().trim().to_owned();
        if query.is_empty() {
            self.results = Vec::new();
            self.selected = 0;
            self.pending_search = false;
            self.search_due_at = None;
            return;
        }

        let generation = self.search_generation.fetch_add(1, Ordering::Relaxed) + 1;
        let request = SearchRequest {
            query,
            snapshot: self.index.load_full(),
            apps: Arc::clone(&self.apps),
            frecency: Arc::clone(&self.frecency),
            generation,
            current_generation: Arc::clone(&self.search_generation),
        };
        if self.search_tx.send(request).is_err() {
            tracing::debug!("search worker closed its request channel");
        } else {
            self.pending_search = true;
        }
    }
}

fn run_search_worker(rx: mpsc::Receiver<SearchRequest>, tx: mpsc::Sender<SearchResponse>) {
    while let Ok(mut request) = rx.recv() {
        // Coalesce to latest request
        while let Ok(newer) = rx.try_recv() {
            request = newer;
        }

        let query = Query::parse(request.query.clone());
        let mut items = request.apps.query(&query, &Default::default());
        for item in &mut items {
            item.score *= request.frecency.boost(&item.id.0);
        }

        let file_ids = search::search_snapshot(
            &request.snapshot,
            &request.query,
            MAX_RESULTS,
            Some((&request.current_generation, request.generation)),
        );

        if request.current_generation.load(Ordering::Relaxed) != request.generation {
            continue;
        }

        for id in file_ids {
            let Some(row) = request.snapshot.row(id) else {
                continue;
            };
            let path = request
                .snapshot
                .path(id)
                .unwrap_or_else(|| row.name().to_owned());
            let mut item = file_item(&path, row.name(), row.flags().is_directory());
            item.score *= request.frecency.boost(&item.id.0);
            items.push(item);
        }

        let mut merged = items;
        merged.sort_by(|a, b| b.score.total_cmp(&a.score));
        merged.truncate(MAX_RESULTS);
        if tx
            .send(SearchResponse {
                query: request.query,
                results: merged,
            })
            .is_err()
        {
            tracing::debug!("launcher closed the search results channel");
            break;
        }
    }
}

fn file_item(path: &str, name: &str, is_dir: bool) -> Item {
    Item {
        id: ItemId(format!("file:{path}")),
        title: name.to_owned(),
        subtitle: Some(path.to_owned()),
        score: if is_dir { 8.0 } else { 10.0 },
        actions: vec![
            Action::Open(path.to_owned()),
            Action::RevealInFolder(std::path::PathBuf::from(path)),
        ],
    }
}

fn open_item(item: &Item) {
    let Some(action) = item.actions.first() else {
        return;
    };
    dispatch_action(action);
}

fn dispatch_action(action: &Action) {
    match action {
        Action::Open(path) => open_path(path),
        Action::RevealInFolder(path) => reveal_in_folder(path),
    }
}

#[cfg(target_os = "windows")]
fn open_path(path: &str) {
    let path = path.to_owned();
    // ShellExecuteW may pump the shell's message loop. Doing that inside a GPUI
    // event handler re-enters the app while it is borrowed, which aborts the
    // process. Hand the call to a worker thread instead
    std::thread::spawn(move || shell_open(&path));
}

#[cfg(target_os = "windows")]
fn shell_open(path: &str) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    // SAFETY: COM is initialised once on this worker thread and balanced below
    let hr = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
    if hr < 0 {
        tracing::warn!(hr, "failed to initialize COM before opening a path");
    }

    let op: Vec<u16> = std::ffi::OsStr::new("open")
        .encode_wide()
        .chain(Some(0))
        .collect();
    let path_w: Vec<u16> = std::ffi::OsStr::new(path)
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: all strings are NUL-terminated UTF-16 buffers that outlive the call
    let code = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            path_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    } as isize;
    if code <= 32 {
        let err = AppError::Shell(code as i32);
        tracing::error!(%err, path, "failed to open path");
    }

    // S_FALSE (1) still requires a matching CoUninitialize
    if hr >= 0 {
        // SAFETY: balances the successful CoInitializeEx above
        unsafe { CoUninitialize() };
    }
}

#[cfg(target_os = "windows")]
fn reveal_in_folder(path: &std::path::Path) {
    use std::os::windows::process::CommandExt;

    // Absolute path: never resolve Explorer through PATH (binary planting)
    let explorer = std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
        .join("explorer.exe");
    let arg = format!("/select,\"{}\"", path.display());
    if let Err(err) = std::process::Command::new(explorer).raw_arg(arg).spawn() {
        tracing::error!(%err, path = %path.display(), "failed to reveal path in Explorer");
    }
}

#[cfg(not(target_os = "windows"))]
fn open_path(_path: &str) {}

#[cfg(not(target_os = "windows"))]
fn reveal_in_folder(_path: &std::path::Path) {}

impl Render for Launcher {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let visible_rows = self.results.len().min(VISIBLE_RESULTS);
        let desired_height = ROW_HEIGHT + visible_rows as f32 * RESULT_HEIGHT;
        if (self.last_window_height - desired_height).abs() > f32::EPSILON {
            self.last_window_height = desired_height;
            window.resize(size(px(WINDOW_WIDTH), px(desired_height)));
        }

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            // Captured before the focused input sees the key, so arrows and
            // enter drive the selection instead of the text cursor
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let control = event.keystroke.modifiers.control;
                match event.keystroke.key.as_str() {
                    "up" => {
                        this.move_selection(-1);
                        cx.stop_propagation();
                        cx.notify();
                    }
                    "down" => {
                        this.move_selection(1);
                        cx.stop_propagation();
                        cx.notify();
                    }
                    "escape" => {
                        this.hide(window);
                        cx.stop_propagation();
                    }
                    "enter" if control => {
                        this.reveal_selected();
                        cx.stop_propagation();
                    }
                    "enter" => {
                        this.activate(this.selected, window, cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
            .child(
                div()
                    .h(px(ROW_HEIGHT))
                    .min_h(px(ROW_HEIGHT))
                    .w_full()
                    .flex()
                    .flex_none()
                    .items_center()
                    .px(px(20.))
                    .child(
                        Input::new(&self.input)
                            .appearance(false)
                            .w_full()
                            .h_full()
                            .px(px(0.))
                            .py(px(0.))
                            .text_size(px(20.))
                            .line_height(px(28.))
                            .text_color(theme.foreground),
                    ),
            )
            .child(render_results(
                &self.results,
                self.selected,
                &self.scroll_handle,
                cx,
                |this, index| this.select(index),
                |this, index, window, cx| this.activate(index, window, cx),
            ))
    }
}
