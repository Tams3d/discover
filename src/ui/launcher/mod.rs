mod actions;
mod query;

pub(crate) use actions::{open_folder, open_path};
use actions::{open_item, reveal_in_folder};
use query::compute_results;

use gpui_kit::component::ActiveTheme;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyWindowHandle, App, Entity, IntoElement, KeyDownEvent, Render, ScrollHandle, Task, Window,
    div, px, size,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::index::{self, Index};
use crate::providers::apps::AppProvider;
use crate::providers::frecency::FrecencyStore;
use crate::providers::{Action, Item, ItemId};
use crate::ui::layout::{RESULT_HEIGHT, ROW_HEIGHT, VISIBLE_RESULTS, WINDOW_WIDTH};
use crate::ui::results::render_results;

/// Search bar view for the launcher window
pub struct Launcher {
    input: Entity<InputState>,
    index: Arc<Index>,
    apps: Arc<AppProvider>,
    frecency: Arc<FrecencyStore>,
    results: Vec<Item>,
    selected: usize,
    /// Short-lived message shown above the results (open errors, copy feedback)
    status: Option<String>,
    /// Debounce plus search pipeline; replacing it cancels the old one
    search_task: Option<Task<()>>,
    /// Height animation; replacing it cancels the previous one
    resize_task: Option<Task<()>>,
    /// App and launch-history load; replacing it cancels the previous one
    sources_task: Option<Task<()>>,
    /// Bumped when launch history is cleared, invalidating in-flight loads
    frecency_epoch: Arc<AtomicU64>,
    /// Last height applied to the window, so redundant resizes are skipped
    last_window_height: f32,
    visible: bool,
    scroll_handle: ScrollHandle,
    search_generation: Arc<AtomicU64>,
    window_handle: AnyWindowHandle,
    config: crate::config::Shared,
    /// Rules hash of the last applied configuration
    last_rules_hash: u64,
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
    pub fn new(window: &mut Window, cx: &mut Context<Self>, config: crate::config::Shared) -> Self {
        let last_rules_hash = config.load().settings_hash();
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
        index::spawn_indexer(Arc::clone(&index), Arc::clone(&config));

        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.focus_input(window, cx);
            } else {
                // Losing focus hides the launcher, like Raycast
                this.hide(window);
            }
        })
        .detach();

        cx.subscribe(&input, |this, _input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.on_query_change(cx);
            }
        })
        .detach();
        // One ping per index change; no timer polls the index
        let index_updates = index.subscribe();
        cx.spawn(async move |this, cx| {
            while index_updates.recv().await.is_ok() {
                let Some(this) = this.upgrade() else {
                    break;
                };
                this.update(cx, |this, cx| {
                    this.schedule_search(cx);
                });
            }
        })
        .detach();

        let mut launcher = Self {
            input,
            index,
            apps: Arc::new(AppProvider::default()),
            frecency: Arc::new(FrecencyStore::default()),
            results: Vec::new(),
            selected: 0,
            status: None,
            search_task: None,
            resize_task: None,
            sources_task: None,
            frecency_epoch: Arc::new(AtomicU64::new(0)),
            last_window_height: ROW_HEIGHT,
            visible: false,
            scroll_handle: ScrollHandle::new(),
            search_generation: Arc::new(AtomicU64::new(0)),
            window_handle: window.window_handle(),
            config,
            last_rules_hash,
        };
        launcher.reload_sources(cx);
        launcher
    }

    /// Applies a reloaded configuration to the running launcher
    pub(crate) fn on_config_changed(&mut self, cx: &mut Context<Self>) {
        let hash = self.config.load().settings_hash();
        if hash != self.last_rules_hash {
            self.last_rules_hash = hash;
            self.index.request_rescan();
        }
        self.schedule_search(cx);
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

    /// Reloads the app list and launch history off the UI thread
    fn reload_sources(&mut self, cx: &mut Context<Self>) {
        // Dropping the previous task cancels it, so an older load cannot
        // overwrite a newer one
        self.sources_task = None;
        let frecency_epoch = Arc::clone(&self.frecency_epoch);
        let loaded_epoch = frecency_epoch.load(Ordering::Relaxed);
        self.sources_task = Some(cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_spawn(async move { (AppProvider::load(), FrecencyStore::load()) })
                .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            this.update(cx, |this, cx| {
                this.apps = Arc::new(loaded.0);
                // A clear that raced the load wins over the old history
                if frecency_epoch.load(Ordering::Relaxed) == loaded_epoch {
                    this.frecency = Arc::new(loaded.1);
                }
                this.schedule_search(cx);
            });
        }));
    }

    /// Saves the index to the cache before quitting
    pub(crate) fn persist_index(&self) {
        crate::index::persist(&self.index);
    }

    /// Rebuilds the index and refreshes the app list
    pub(crate) fn request_rescan(&mut self, cx: &mut Context<Self>) {
        self.index.request_rescan();
        self.reload_sources(cx);
    }

    /// Drops the in-memory launch history after the store was deleted
    pub(crate) fn clear_frecency(&mut self, cx: &mut Context<Self>) {
        self.frecency_epoch.fetch_add(1, Ordering::Relaxed);
        self.frecency = Arc::new(FrecencyStore::default());
        self.schedule_search(cx);
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.select(index);
        let Some(item) = self.selected_item().cloned() else {
            return;
        };
        // Shell targets (packaged apps) are not filesystem paths
        if let Some(Action::Open(path)) = item
            .actions
            .iter()
            .find(|action| matches!(action, Action::Open(_)))
        {
            let display = path.to_string_lossy();
            if !display.starts_with(crate::providers::apps::SHELL_PREFIX)
                && !std::path::Path::new(path).exists()
            {
                self.status = Some(format!("Not found: {display}"));
                let height = self.desired_height();
                self.animate_height(height, cx);
                cx.notify();
                return;
            }
        }
        self.record_launch(&item.id);
        open_item(&item, cx);

        self.clear_query(window, cx);
        self.hide(window);
    }

    /// Empties the query and the result list, and shrinks the window back
    fn clear_query(&mut self, window: &mut Window, cx: &mut App) {
        // Cancel any in-flight search so it cannot repaint stale results
        self.search_task = None;
        self.search_generation.fetch_add(1, Ordering::Relaxed);

        self.input.update(cx, |state, cx| {
            state.set_value("", window, cx);
        });
        self.results.clear();
        self.selected = 0;
        self.status = None;
        if (self.last_window_height - ROW_HEIGHT).abs() > f32::EPSILON {
            self.last_window_height = ROW_HEIGHT;
            window.resize(size(px(WINDOW_WIDTH), px(ROW_HEIGHT)));
        }
    }

    fn copy_selected(&mut self, cx: &mut App) {
        let Some(item) = self.selected_item() else {
            return;
        };
        let Some(Action::CopyText(text)) = item
            .actions
            .iter()
            .find(|action| matches!(action, Action::CopyText(_)))
        else {
            return;
        };
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.clone()));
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
        self.status = None;
        self.schedule_search(cx);
    }

    /// Debounces and runs one search; replacing the task cancels the old one
    fn schedule_search(&mut self, cx: &mut Context<Self>) {
        // Dropping the previous task cancels it
        self.search_task = None;

        let query = self.input.read(cx).value().as_ref().trim().to_owned();
        let generation = self.search_generation.fetch_add(1, Ordering::Relaxed) + 1;
        let current = Arc::clone(&self.search_generation);
        let snapshot = self.index.load_full();
        let apps = Arc::clone(&self.apps);
        let frecency = Arc::clone(&self.frecency);
        let (debounce, limit) = {
            let config = self.config.load();
            (
                std::time::Duration::from_millis(config.search.debounce_ms),
                config.search.max_results,
            )
        };

        self.search_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(debounce).await;
            if current.load(Ordering::Relaxed) != generation {
                return;
            }

            let results = if query.is_empty() {
                Vec::new()
            } else {
                cx.background_spawn(async move {
                    compute_results(snapshot, query, apps, frecency, current, generation, limit)
                })
                .await
            };

            let Some(this) = this.upgrade() else {
                return;
            };
            this.update(cx, |this, cx| {
                if this.search_generation.load(Ordering::Relaxed) == generation {
                    this.set_results(results, cx);
                }
                let height = this.desired_height();
                this.animate_height(height, cx);
            });
        }));
    }

    /// Grows or shrinks the window with an ease-out animation
    fn animate_height(&mut self, target: f32, cx: &mut Context<Self>) {
        // Replacing the task cancels the previous animation
        self.resize_task = None;

        let from = self.last_window_height;
        if (from - target).abs() <= f32::EPSILON {
            return;
        }
        self.last_window_height = target;

        let window_handle = self.window_handle;
        let started = std::time::Instant::now();
        // Seconds for a full resize
        const DURATION: f32 = 0.18;

        self.resize_task = Some(cx.spawn(async move |_, cx| {
            loop {
                let progress = (started.elapsed().as_secs_f32() / DURATION).min(1.0);
                // Ease-out quint: quick start, gentle settle
                let eased = 1.0 - (1.0 - progress).powi(5);
                let height = from + (target - from) * eased;
                if let Err(err) = cx.update_window(window_handle, |_, window, _| {
                    window.resize(size(px(WINDOW_WIDTH), px(height)));
                }) {
                    tracing::debug!(?err, "launcher window closed during resize");
                    return;
                }
                if progress >= 1.0 {
                    return;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(16))
                    .await;
            }
        }));
    }

    fn set_results(&mut self, results: Vec<Item>, cx: &mut Context<Self>) {
        self.results = results;
        self.selected = 0;
        self.scroll_handle.scroll_to_item(0);
        cx.notify();
    }

    fn desired_height(&self) -> f32 {
        let rows = self.results.len().min(VISIBLE_RESULTS) + usize::from(self.status.is_some());
        ROW_HEIGHT + rows as f32 * RESULT_HEIGHT
    }
}

impl Render for Launcher {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();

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
                    "c" if control && event.keystroke.modifiers.shift => {
                        this.copy_selected(cx);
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
            .children(self.status.clone().map(|status| {
                div()
                    .h(px(RESULT_HEIGHT))
                    .flex_none()
                    .flex()
                    .items_center()
                    .px(px(20.))
                    .text_size(px(12.))
                    .text_color(theme.muted_foreground)
                    .whitespace_nowrap()
                    .truncate()
                    .child(status)
            }))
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
