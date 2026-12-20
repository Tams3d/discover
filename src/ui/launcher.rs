use gpui_kit::component::ActiveTheme;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{Context, Entity, IntoElement, Render, Window, div, px, size};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Instant;

use crate::config::{MAX_RESULTS, RESULT_HEIGHT, ROW_HEIGHT, SEARCH_DEBOUNCE, WINDOW_WIDTH};
use crate::search::{self, FileEntry, IndexMessage};

use crate::error::AppError;
use crate::providers::apps::AppProvider;
use crate::providers::frecency::FrecencyStore;
use crate::providers::{Action, Item, ItemId, Provider, Query};
use crate::ui::results::render_results;

struct SearchRequest {
    query: String,
    priority: Arc<Vec<FileEntry>>,
    regular: Arc<Vec<FileEntry>>,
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
    priority_entries: Arc<Vec<FileEntry>>,
    entries: Arc<Vec<FileEntry>>,
    apps: Arc<AppProvider>,
    frecency: Arc<FrecencyStore>,
    results: Vec<Item>,
    selected: usize,
    index_rx: mpsc::Receiver<IndexMessage>,
    search_tx: mpsc::Sender<SearchRequest>,
    search_rx: mpsc::Receiver<SearchResponse>,
    pending_search: bool,
    search_due_at: Option<Instant>,
    last_window_height: f32,
    visible: bool,
    search_generation: Arc<AtomicU64>,
}

impl Launcher {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search apps and files..."));
        input.update(cx, |state, cx| state.focus(window, cx));

        let (tx, rx) = mpsc::channel();
        search::spawn_index(tx);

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
                    let mut index_changed = false;
                    while let Ok(message) = this.index_rx.try_recv() {
                        match message {
                            IndexMessage::Replace { priority, regular } => {
                                this.priority_entries = Arc::new(priority);
                                this.entries = Arc::new(regular);
                                index_changed = true;
                            }
                            IndexMessage::Append { priority, regular } => {
                                Arc::make_mut(&mut this.priority_entries).extend(priority);
                                Arc::make_mut(&mut this.entries).extend(regular);
                                index_changed = true;
                            }
                        }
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
                            this.selected = this.selected.min(this.results.len().saturating_sub(1));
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
            priority_entries: Arc::new(Vec::new()),
            entries: Arc::new(Vec::new()),
            apps,
            frecency,
            results: Vec::new(),
            selected: 0,
            index_rx: rx,
            search_tx,
            search_rx: result_rx,
            pending_search: false,
            search_due_at: None,
            last_window_height: ROW_HEIGHT,
            visible: false,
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

    #[allow(dead_code)]
    pub(crate) fn move_selection(&mut self, delta: isize) {
        if self.results.is_empty() {
            self.selected = 0;
            return;
        }
        let len = self.results.len() as isize;
        let next = (self.selected as isize + delta).clamp(0, len - 1);
        self.selected = next as usize;
    }

    #[allow(dead_code)]
    pub(crate) fn selected_item(&self) -> Option<Item> {
        self.results.get(self.selected).cloned()
    }

    #[allow(dead_code)]
    pub(crate) fn record_launch(&mut self, id: &ItemId) {
        let frecency = Arc::make_mut(&mut self.frecency);
        frecency.record_launch(&id.0);
        frecency.save();
    }

    fn on_query_change(&mut self, cx: &mut Context<Self>) {
        // Cancel in-flight scans immediately; the debounced request starts the next one.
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
        // Debounce rapid typing; keeps UI responsive and avoids redundant scans.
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
            priority: Arc::clone(&self.priority_entries),
            regular: Arc::clone(&self.entries),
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
        // Coalesce to latest request.
        while let Ok(newer) = rx.try_recv() {
            request = newer;
        }

        let query = Query::parse(request.query.clone());
        let mut items = request.apps.query(&query, &Default::default());
        for item in &mut items {
            item.score *= request.frecency.boost(&item.id.0);
        }

        let mut file_items = Vec::new();
        let _ = search::search_stream(
            &request.priority,
            &request.regular,
            &request.query,
            MAX_RESULTS,
            Some((&request.current_generation, request.generation)),
            |partial| {
                let mapped = partial
                    .iter()
                    .map(file_item)
                    .map(|mut item| {
                        item.score *= request.frecency.boost(&item.id.0);
                        item
                    })
                    .collect::<Vec<_>>();
                let mut merged = items.clone();
                merged.extend(mapped.clone());
                merged.sort_by(|a, b| {
                    b.score
                        .partial_cmp(&a.score)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                merged.truncate(MAX_RESULTS);
                if tx
                    .send(SearchResponse {
                        query: request.query.clone(),
                        results: merged,
                    })
                    .is_err()
                {
                    tracing::debug!("launcher closed the search results channel");
                }
                file_items = mapped;
            },
        );

        if request.current_generation.load(Ordering::Relaxed) != request.generation {
            continue;
        }

        let mut merged = items;
        merged.extend(file_items);
        merged.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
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

fn file_item(entry: &FileEntry) -> Item {
    let path = entry.path.clone();
    Item {
        id: ItemId(format!("file:{path}")),
        title: entry.name.clone(),
        subtitle: Some(path.clone()),
        score: 10.0,
        actions: vec![
            Action::Open(path.clone()),
            Action::RevealInFolder(std::path::PathBuf::from(&path)),
        ],
    }
}

#[allow(dead_code)]
fn open_item(item: &Item) {
    let Some(action) = item.actions.first() else {
        return;
    };
    dispatch_action(action);
}

#[allow(dead_code)]
fn dispatch_action(action: &Action) {
    match action {
        Action::Open(path) => open_path(path),
        Action::RevealInFolder(path) => reveal_in_folder(path),
    }
}

#[cfg(target_os = "windows")]
fn open_path(path: &str) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let op: Vec<u16> = std::ffi::OsStr::new("open")
        .encode_wide()
        .chain(Some(0))
        .collect();
    let path_w: Vec<u16> = std::ffi::OsStr::new(path)
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: all strings are NUL-terminated UTF-16 buffers that outlive the call.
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
}

#[cfg(target_os = "windows")]
fn reveal_in_folder(path: &std::path::Path) {
    use std::os::windows::process::CommandExt;

    let arg = format!("/select,\"{}\"", path.display());
    if let Err(err) = std::process::Command::new("explorer.exe")
        .raw_arg(arg)
        .spawn()
    {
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
        let desired_height = ROW_HEIGHT + (self.results.len() as f32 * RESULT_HEIGHT);
        if (self.last_window_height - desired_height).abs() > f32::EPSILON {
            self.last_window_height = desired_height;
            window.resize(size(px(WINDOW_WIDTH), px(desired_height)));
        }

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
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
            .child(
                div()
                    .flex_1()
                    .w_full()
                    .overflow_hidden()
                    .child(render_results(&self.results, self.selected, cx)),
            )
    }
}
