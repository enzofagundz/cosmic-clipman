// SPDX-License-Identifier: Apache-2.0

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::Local;
use cosmic::iced::platform_specific::shell::wayland::commands::popup::{destroy_popup, get_popup};
use cosmic::iced::{
    Alignment, Length, Limits, Subscription,
    core::text::EllipsizeHeightLimit,
    futures,
    widget::text::{Ellipsize, Wrapping},
    window::Id,
};
use cosmic::prelude::*;
use cosmic::widget;
use futures::{SinkExt, StreamExt};

use crate::dbus::{self, IpcRequest};
use crate::domain::{self, Item, RETENTION_LIMIT, SENSITIVE_TIMEOUT_SECS};
use crate::fl;
use crate::image_work::{AdmissionError, Executor, QUEUE_CAPACITY};
use crate::inject;
use crate::notify;
use crate::paste::{self, Decision};
use crate::store::{ImageDescriptor, Insert, Store};
use crate::watcher::{self, ClipEvent, Shared};

const POPUP_MAX_HEIGHT: f32 = 640.0;
const POPUP_LIST_HEIGHT: f32 = 380.0;
const POPUP_MIN_WIDTH: f32 = 360.0;
const PASTE_DEADLINE: Duration = Duration::from_millis(600);
const PASTE_GRACE: Duration = Duration::from_millis(400);

pub struct App {
    core: cosmic::Core,
    popup: Option<Id>,
    store: Option<Store>,
    items: Vec<Item>,
    thumbnails: HashMap<i64, (String, cosmic::iced::widget::image::Handle)>,
    thumbnail_pending: HashMap<i64, String>,
    thumbnail_failed: HashMap<i64, String>,
    image_worker: Executor,
    query: String,
    search_id: widget::Id,
    selected: usize,
    incognito: bool,
    shared: Arc<Shared>,
    paste: paste::Gate,
    paste_popup: Option<Id>,
    status: Option<String>,
    confirm_clear: bool,
}

#[derive(Debug, Clone)]
pub enum Message {
    TogglePopup,
    PopupClosed(Id),
    Clip(ClipEvent, Option<Arc<tokio::sync::OwnedSemaphorePermit>>),
    ImageInspected {
        captured_at: f64,
        result: Arc<Result<crate::images::ImageInput, String>>,
        permit: Arc<tokio::sync::OwnedSemaphorePermit>,
    },
    ImageValidated {
        captured_at: f64,
        result: Arc<Result<crate::images::ValidatedImage, String>>,
        permit: Arc<tokio::sync::OwnedSemaphorePermit>,
    },
    Capturing(bool),
    Query(String),
    Key(cosmic::iced::keyboard::Event),
    Ipc(IpcRequest),
    Activate(Option<i64>),
    Copy(Option<i64>),
    ClipboardWritten {
        epoch: Option<u64>,
        result: Result<(), String>,
    },
    PasteDeadline(u64),
    TogglePin(Option<i64>),
    Delete(Option<i64>),
    ClearRequest,
    ClearConfirm,
    ClearCancel,
    Incognito(bool),
    PasteResult(Result<(), String>),
    PasteFailureNotified,
    Tick,
    ThumbnailLoaded(ImageDescriptor, Result<crate::images::Thumbnail, String>),
}

impl App {
    fn now() -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs_f64())
            .unwrap_or_default()
    }

    fn reload(&mut self) {
        if let Some(store) = &self.store {
            match store.list(RETENTION_LIMIT) {
                Ok(items) => {
                    self.items = items;
                    let live: HashMap<i64, &str> = self
                        .items
                        .iter()
                        .filter_map(|item| {
                            item.image
                                .as_ref()
                                .map(|image| (item.id, image.hash.as_str()))
                        })
                        .collect();
                    self.thumbnails
                        .retain(|id, (hash, _)| live.get(id).is_some_and(|live| *live == hash));
                    self.thumbnail_failed
                        .retain(|id, hash| live.get(id).is_some_and(|live| *live == hash));
                }
                Err(err) => self.status = Some(err.to_string()),
            }
        }
        let count = self.visible().len();
        if count == 0 {
            self.selected = 0;
        } else if self.selected >= count {
            self.selected = count - 1;
        }
    }

    fn request_thumbnails(&mut self) -> Task<cosmic::Action<Message>> {
        let Some(store) = &self.store else {
            return Task::none();
        };
        let ids = self
            .items
            .iter()
            .filter(|item| item.image.is_some())
            .map(|item| item.id)
            .filter(|id| {
                !self.thumbnails.contains_key(id)
                    && !self.thumbnail_pending.contains_key(id)
                    && !self.thumbnail_failed.contains_key(id)
            })
            .take((QUEUE_CAPACITY + 1).saturating_sub(self.thumbnail_pending.len()))
            .collect::<Vec<_>>();
        let mut requests = Vec::new();
        for id in ids {
            let descriptor = match store.image_descriptor(id) {
                Ok(descriptor) => descriptor,
                Err(err) => {
                    self.status = Some(err.to_string());
                    continue;
                }
            };
            let source = descriptor.clone();
            match self
                .image_worker
                .try_execute(move || source.thumbnail().map_err(|err| err.to_string()))
            {
                Ok(result) => {
                    self.thumbnail_pending
                        .insert(id, descriptor.hash().to_owned());
                    requests.push(cosmic::task::future(async move {
                        let result = result
                            .await
                            .unwrap_or_else(|_| Err("image worker stopped".into()));
                        Message::ThumbnailLoaded(descriptor, result)
                    }));
                }
                Err(AdmissionError::Full) => break,
                Err(AdmissionError::Closed) => {
                    self.status = Some("image worker unavailable".into());
                    break;
                }
            }
        }
        Task::batch(requests)
    }

    fn cache_thumbnail(&mut self, id: i64, hash: &str, thumbnail: crate::images::Thumbnail) {
        if self.items.iter().any(|item| {
            item.id == id && item.image.as_ref().is_some_and(|image| image.hash == hash)
        }) {
            self.thumbnails.insert(
                id,
                (
                    hash.to_owned(),
                    cosmic::iced::widget::image::Handle::from_rgba(
                        thumbnail.width,
                        thumbnail.height,
                        thumbnail.rgba,
                    ),
                ),
            );
        }
    }

    /// Items matching the current search, in display order.
    fn visible(&self) -> Vec<&Item> {
        self.items
            .iter()
            .filter(|item| item.matches(&self.query))
            .collect()
    }

    fn selected_id(&self) -> Option<i64> {
        self.visible().get(self.selected).map(|item| item.id)
    }

    fn move_selection(&mut self, delta: isize) {
        let count = self.visible().len();
        if count == 0 {
            self.selected = 0;
            return;
        }
        let next = self.selected as isize + delta;
        self.selected = next.clamp(0, count as isize - 1) as usize;
    }

    fn item(&self, id: i64) -> Option<Item> {
        self.items.iter().find(|item| item.id == id).cloned()
    }

    fn open_popup(&mut self) -> Task<cosmic::Action<Message>> {
        if self.popup.is_some() {
            return Task::none();
        }
        let Some(main_id) = self.core.main_window_id() else {
            return Task::none();
        };
        let new_id = Id::unique();
        self.popup = Some(new_id);
        let mut settings = self
            .core
            .applet
            .get_popup_settings(main_id, new_id, None, None, None);
        settings.positioner.size_limits = Limits::NONE
            .max_width(520.0)
            .min_width(POPUP_MIN_WIDTH)
            .min_height(360.0)
            .max_height(POPUP_MAX_HEIGHT);
        Task::batch(vec![
            get_popup(settings),
            widget::text_input::focus(self.search_id.clone()),
        ])
    }

    fn close_popup(&mut self) -> Task<cosmic::Action<Message>> {
        match self.popup.take() {
            Some(id) => destroy_popup(id),
            None => Task::none(),
        }
    }

    fn cancel_paste(&mut self) {
        self.paste.disarm();
        self.paste_popup = None;
    }

    /// Handle the popup's close request and inject once a pending paste is
    /// ready.
    fn popup_closed(&mut self, id: Id) -> Task<cosmic::Action<Message>> {
        if self.popup == Some(id) {
            self.popup = None;
        }
        if self.paste_popup == Some(id) {
            self.paste_popup = None;
            if self.paste.popup_closed() == Decision::Inject {
                return self.inject_task();
            }
        }
        Task::none()
    }

    fn toggle_popup(&mut self) -> Task<cosmic::Action<Message>> {
        if self.popup.is_some() {
            self.close_popup()
        } else {
            self.open_popup()
        }
    }

    /// Show the popup, refreshing the list first, so a shortcut always lands on
    /// current data.
    fn show_popup(&mut self) -> Task<cosmic::Action<Message>> {
        self.reload();
        self.open_popup()
    }

    fn copy_task(&mut self, id: i64, then_paste: bool) -> Task<cosmic::Action<Message>> {
        let Some(store) = &self.store else {
            return Task::none();
        };
        let Some(item) = self.item(id) else {
            return Task::none();
        };
        let image = if item.image.is_some() {
            match store.image_descriptor(id) {
                Ok(image) => Some(image),
                Err(err) => {
                    self.status = Some(err.to_string());
                    return Task::none();
                }
            }
        } else {
            None
        };
        let shared = self.shared.clone();
        let image_write = if let Some(image) = image {
            let shared = shared.clone();
            match self.image_worker.try_execute(move || {
                let payload = image.load().map_err(|err| err.to_string())?;
                shared.arm_self_copy(Instant::now());
                watcher::set_payload(&payload)
            }) {
                Ok(result) => Some(result),
                Err(err) => {
                    if then_paste {
                        self.cancel_paste();
                    }
                    self.status = Some(
                        match err {
                            AdmissionError::Full => "image worker busy; try again",
                            AdmissionError::Closed => "image worker unavailable",
                        }
                        .into(),
                    );
                    return Task::none();
                }
            }
        } else {
            None
        };
        if let Some(store) = &mut self.store
            && let Err(err) = store.touch(id, Self::now())
        {
            self.status = Some(err.to_string());
        }
        self.reload();

        let epoch = then_paste.then(|| {
            self.paste_popup = self.popup;
            self.paste.arm()
        });
        let write = cosmic::task::future(async move {
            let result = if let Some(result) = image_write {
                result
                    .await
                    .unwrap_or_else(|_| Err("image job failed".into()))
            } else {
                tokio::task::spawn_blocking(move || {
                    shared.arm_self_copy(Instant::now());
                    watcher::set_text(&item.text)
                })
                .await
                .unwrap_or_else(|err| Err(format!("clipboard worker failed: {err}")))
            };
            Message::ClipboardWritten { epoch, result }
        });

        if then_paste {
            let deadline = epoch.expect("armed a paste");
            Task::batch(vec![
                self.close_popup(),
                write,
                cosmic::task::future(async move {
                    tokio::time::sleep(PASTE_DEADLINE).await;
                    Message::PasteDeadline(deadline)
                }),
            ])
        } else {
            write
        }
    }

    fn inject_task(&mut self) -> Task<cosmic::Action<Message>> {
        self.paste_popup = None;
        cosmic::task::future(async {
            tokio::time::sleep(PASTE_GRACE).await;
            let result = match tokio::task::spawn_blocking(inject::press_ctrl_v).await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(err)) => Err(err.to_string()),
                Err(err) => Err(format!("paste worker failed: {err}")),
            };
            Message::PasteResult(result)
        })
    }

    fn delete(&mut self, id: i64) {
        if let Some(store) = &mut self.store
            && let Err(err) = store.delete(id)
        {
            self.status = Some(err.to_string());
        }
        self.reload();
    }

    fn toggle_pin(&mut self, id: i64) {
        let Some(item) = self.item(id) else {
            return;
        };
        if let Some(store) = &mut self.store
            && let Err(err) = store.set_pin(id, !item.pinned)
        {
            self.status = Some(err.to_string());
        }
        self.reload();
    }

    fn purge_sensitive(&mut self) {
        let Some(store) = &mut self.store else {
            return;
        };
        match store.purge_expired_sensitive(Self::now(), SENSITIVE_TIMEOUT_SECS) {
            Ok(0) => {}
            Ok(_) => self.reload(),
            Err(err) => self.status = Some(err.to_string()),
        }
    }

    fn handle_key(
        &mut self,
        event: cosmic::iced::keyboard::Event,
    ) -> Task<cosmic::Action<Message>> {
        use cosmic::iced::keyboard::Key;
        use cosmic::iced::keyboard::key::Named;

        let cosmic::iced::keyboard::Event::KeyPressed { key, .. } = event else {
            return Task::none();
        };
        match key {
            Key::Named(Named::Escape) => {
                self.cancel_paste();
                self.close_popup()
            }
            Key::Named(Named::ArrowDown) => {
                self.move_selection(1);
                Task::none()
            }
            Key::Named(Named::ArrowUp) => {
                self.move_selection(-1);
                Task::none()
            }
            Key::Named(Named::Enter) => {
                let Some(id) = self.selected_id() else {
                    return Task::none();
                };
                let task = self.copy_task(id, true);
                Task::batch(vec![self.close_popup(), task])
            }
            Key::Named(Named::Delete) => {
                if let Some(id) = self.selected_id() {
                    self.delete(id);
                }
                Task::none()
            }
            Key::Character(character) if character.eq_ignore_ascii_case("p") => {
                if let Some(id) = self.selected_id() {
                    self.toggle_pin(id);
                }
                Task::none()
            }
            _ => Task::none(),
        }
    }

    fn row_meta(item: &Item) -> String {
        chrono::DateTime::from_timestamp(item.accessed_at as i64, 0)
            .map(|stamp| stamp.with_timezone(&Local).format("%H:%M").to_string())
            .unwrap_or_default()
    }
}

impl cosmic::Application for App {
    type Executor = cosmic::executor::Default;
    type Flags = ();
    type Message = Message;

    const APP_ID: &'static str = "io.github.enzofagundz.CosmicClipman";

    fn core(&self) -> &cosmic::Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut cosmic::Core {
        &mut self.core
    }

    fn init(
        core: cosmic::Core,
        _flags: Self::Flags,
    ) -> (Self, Task<cosmic::Action<Self::Message>>) {
        let (store, status) = match Store::open_default() {
            Ok(store) => (Some(store), None),
            Err(err) => (
                Store::open_in_memory().ok(),
                Some(format!("history unavailable: {err}")),
            ),
        };
        let mut app = App {
            core,
            popup: None,
            store,
            items: Vec::new(),
            thumbnails: HashMap::new(),
            thumbnail_pending: HashMap::new(),
            thumbnail_failed: HashMap::new(),
            image_worker: Executor::shared(),
            query: String::new(),
            search_id: widget::Id::new("clipman-search"),
            selected: 0,
            incognito: false,
            shared: Arc::new(Shared::default()),
            paste: paste::Gate::new(),
            paste_popup: None,
            status,
            confirm_clear: false,
        };
        app.reload();
        let task = app.request_thumbnails();
        (app, task)
    }

    fn on_close_requested(&self, id: Id) -> Option<Message> {
        Some(Message::PopupClosed(id))
    }

    fn view(&self) -> Element<'_, Self::Message> {
        self.core
            .applet
            .icon_button("edit-paste-symbolic")
            .on_press(Message::TogglePopup)
            .into()
    }

    fn view_window(&self, _id: Id) -> Element<'_, Self::Message> {
        let visible = self.visible();
        let selected_id = visible.get(self.selected).map(|item| item.id);
        let mut list = widget::list_column();
        if visible.is_empty() {
            let message = if self.query.trim().is_empty() {
                fl!("empty")
            } else {
                fl!("no-results")
            };
            list = list.add(
                widget::container(widget::text::body(message))
                    .center_x(Length::Fill)
                    .center_y(Length::Fixed(POPUP_LIST_HEIGHT)),
            );
        } else {
            let mut last_group: Option<domain::Group> = None;
            for (group, rows) in domain::grouped(&visible, Local::now()) {
                if last_group != Some(group) {
                    list = list.add(
                        widget::container(widget::text::heading(group.label()))
                            .padding([8.0, 0.0, 2.0, 0.0]),
                    );
                    last_group = Some(group);
                }
                for item in rows {
                    let mut cells: Vec<Element<'_, Message>> = Vec::new();
                    if item.image.is_some() {
                        let thumbnail = self
                            .thumbnails
                            .get(&item.id)
                            .map(|(_, handle)| {
                                widget::image(handle.clone())
                                    .width(Length::Fixed(48.0))
                                    .height(Length::Fixed(48.0))
                                    .into()
                            })
                            .unwrap_or_else(|| {
                                widget::container(widget::text::body("▧"))
                                    .width(Length::Fixed(48.0))
                                    .height(Length::Fixed(48.0))
                                    .center_x(Length::Fixed(48.0))
                                    .center_y(Length::Fixed(48.0))
                                    .into()
                            });
                        cells.push(thumbnail);
                    }
                    let preview = widget::text::body(item.preview())
                        .width(Length::Fill)
                        .wrapping(Wrapping::None)
                        .ellipsize(Ellipsize::End(EllipsizeHeightLimit::Lines(1)));
                    cells.push(preview.into());
                    cells.push(widget::text::caption(Self::row_meta(item)).into());
                    let row = widget::row(cells).spacing(8).align_y(Alignment::Center);
                    list = list.add(
                        widget::list::button(row)
                            .on_press(Message::Activate(Some(item.id)))
                            .selected(selected_id == Some(item.id)),
                    );
                }
            }
        }

        let mut content = widget::column(vec![
            widget::text_input::search_input(fl!("search-placeholder"), &self.query)
                .id(self.search_id.clone())
                .on_input(Message::Query)
                .width(Length::Fill)
                .into(),
        ])
        .spacing(12);

        if let Some(status) = &self.status {
            content = content.push(widget::text::caption(status.clone()).width(Length::Fill));
        }

        if self.confirm_clear {
            content = content.push(
                widget::column(vec![
                    widget::text::body(fl!("clear-confirm")).into(),
                    widget::text::caption(fl!("clear-confirm-body")).into(),
                    widget::row(vec![
                        widget::button::destructive(fl!("clear"))
                            .on_press(Message::ClearConfirm)
                            .into(),
                        widget::button::standard(fl!("cancel"))
                            .on_press(Message::ClearCancel)
                            .into(),
                    ])
                    .spacing(8)
                    .into(),
                ])
                .spacing(6),
            );
        }

        content = content
            .push(widget::scrollable(list).height(cosmic::iced::Length::Fixed(POPUP_LIST_HEIGHT)));

        let mut actions: Vec<Element<'_, Message>> = Vec::new();
        if let Some(id) = selected_id {
            let pinned = self.item(id).is_some_and(|item| item.pinned);
            actions.push(
                widget::button::standard(if pinned { fl!("unpin") } else { fl!("pin") })
                    .on_press(Message::TogglePin(Some(id)))
                    .into(),
            );
            actions.push(
                widget::button::standard(fl!("copy"))
                    .on_press(Message::Copy(Some(id)))
                    .into(),
            );
            actions.push(
                widget::button::standard(fl!("delete"))
                    .on_press(Message::Delete(Some(id)))
                    .into(),
            );
        }
        if !actions.is_empty() {
            content = content.push(widget::row(actions).spacing(8));
        }

        content = content.push(
            widget::row(vec![
                widget::text::body(fl!("incognito")).into(),
                widget::toggler(self.incognito)
                    .on_toggle(Message::Incognito)
                    .into(),
                widget::Space::new().width(Length::Fill).into(),
                widget::button::destructive(fl!("clear"))
                    .on_press(Message::ClearRequest)
                    .into(),
            ])
            .spacing(8)
            .align_y(Alignment::Center),
        );

        let content = content.padding(16);
        self.core.applet.popup_container(content).into()
    }

    fn subscription(&self) -> Subscription<Self::Message> {
        Subscription::batch(vec![
            service_subscription(self.shared.clone()),
            cosmic::iced::time::every(Duration::from_secs(1)).map(|_| Message::Tick),
            cosmic::iced::keyboard::listen().map(Message::Key),
        ])
    }

    fn update(&mut self, message: Self::Message) -> Task<cosmic::Action<Self::Message>> {
        match message {
            Message::TogglePopup | Message::Ipc(IpcRequest::Toggle) => {
                if self.popup.is_some() || self.paste.is_pending() {
                    self.cancel_paste();
                }
                return self.toggle_popup();
            }
            Message::PopupClosed(id) => return self.popup_closed(id),
            Message::Capturing(owned) => {
                if !owned {
                    self.status = Some("another applet instance is recording".into());
                }
            }
            Message::Clip(ClipEvent::Text(text), _) => {
                if self.shared.incognito() {
                    return Task::none();
                }
                if let Some(store) = &mut self.store
                    && let Err(err) = store.insert_text(&text, false, Self::now())
                {
                    self.status = Some(err.to_string());
                }
                self.reload();
            }
            Message::Clip(ClipEvent::Image { mime, bytes }, permit) => {
                if self.shared.incognito() {
                    return Task::none();
                }
                let Some(permit) = permit else {
                    self.status = Some("image capture admission unavailable".into());
                    return Task::none();
                };
                let worker = self.image_worker.clone();
                let captured_at = Self::now();
                return cosmic::task::future(async move {
                    let result = worker
                        .run(move || crate::images::inspect(bytes, mime))
                        .await;
                    Message::ImageInspected {
                        captured_at,
                        result: Arc::new(result),
                        permit,
                    }
                });
            }
            Message::ImageInspected {
                captured_at,
                result,
                permit,
            } => {
                if self.shared.incognito() {
                    return Task::none();
                }
                match result.as_ref() {
                    Ok(input) => {
                        let preflight = self
                            .store
                            .as_ref()
                            .ok_or_else(|| "history unavailable".to_string())
                            .and_then(|store| {
                                store
                                    .preflight_image(input.hash(), input.byte_len())
                                    .map_err(|err| err.to_string())
                            });
                        if let Err(err) = preflight {
                            self.status = Some(err);
                            return self.request_thumbnails();
                        }
                        let input = input.clone();
                        let worker = self.image_worker.clone();
                        return cosmic::task::future(async move {
                            let result = worker.run(move || input.validate()).await;
                            Message::ImageValidated {
                                captured_at,
                                result: Arc::new(result),
                                permit,
                            }
                        });
                    }
                    Err(err) => self.status = Some(err.clone()),
                }
                return self.request_thumbnails();
            }
            Message::ImageValidated {
                captured_at,
                result,
                permit: _permit,
            } => {
                if self.shared.incognito() {
                    return Task::none();
                }
                match result.as_ref() {
                    Ok(validated) => {
                        let inserted = self
                            .store
                            .as_mut()
                            .ok_or_else(|| "history unavailable".to_string())
                            .and_then(|store| {
                                store
                                    .insert_validated_image(validated, captured_at)
                                    .map_err(|err| err.to_string())
                            });
                        self.reload();
                        match inserted {
                            Ok(Insert::New(id) | Insert::Bumped(id)) => self.cache_thumbnail(
                                id,
                                validated.hash(),
                                validated.thumbnail().clone(),
                            ),
                            Ok(Insert::Skipped) => {}
                            Err(err) => self.status = Some(err),
                        }
                    }
                    Err(err) => self.status = Some(err.clone()),
                }
                return self.request_thumbnails();
            }
            Message::Clip(ClipEvent::Failed(err), _) => self.status = Some(err),
            Message::Query(query) => {
                self.query = query;
                self.selected = 0;
            }
            Message::Key(event) => return self.handle_key(event),
            Message::Ipc(IpcRequest::Show) => {
                self.cancel_paste();
                return self.show_popup();
            }
            Message::Ipc(IpcRequest::Hide) => {
                self.cancel_paste();
                return self.close_popup();
            }
            Message::Activate(Some(id)) => return self.copy_task(id, true),
            Message::Copy(Some(id)) => return self.copy_task(id, false),
            Message::ClipboardWritten { epoch, result } => match result {
                Ok(()) => {
                    if let Some(epoch) = epoch
                        && self.paste.clipboard_ready(epoch) == Decision::Inject
                    {
                        return self.inject_task();
                    }
                }
                Err(err) => {
                    self.status = Some(err);
                    if epoch.is_some() {
                        self.cancel_paste();
                    }
                }
            },
            Message::PasteDeadline(epoch) => {
                if self.paste.deadline(epoch) == Decision::Inject {
                    return self.inject_task();
                }
            }
            Message::Activate(None) | Message::Copy(None) => {}
            Message::TogglePin(Some(id)) => self.toggle_pin(id),
            Message::TogglePin(None) => {}
            Message::Delete(Some(id)) => self.delete(id),
            Message::Delete(None) => {}
            Message::ClearRequest => self.confirm_clear = true,
            Message::ClearCancel => self.confirm_clear = false,
            Message::ClearConfirm => {
                self.confirm_clear = false;
                if let Some(store) = &mut self.store
                    && let Err(err) = store.clear_unpinned()
                {
                    self.status = Some(err.to_string());
                }
                self.reload();
            }
            Message::Incognito(on) => {
                self.incognito = on;
                self.shared.set_incognito(on);
            }
            Message::PasteResult(Err(err)) => {
                self.status = Some(err);
                self.paste.failure();
                self.paste_popup = None;
                return cosmic::task::future(async {
                    let _ = notify::paste_failed().await;
                    Message::PasteFailureNotified
                });
            }
            Message::PasteResult(Ok(())) => self.status = None,
            Message::PasteFailureNotified => {}
            Message::ThumbnailLoaded(descriptor, result) => {
                let id = descriptor.id();
                if self
                    .thumbnail_pending
                    .get(&id)
                    .is_some_and(|hash| hash == descriptor.hash())
                {
                    self.thumbnail_pending.remove(&id);
                }
                if descriptor.is_current(&self.items) {
                    match result {
                        Ok(thumbnail) => self.cache_thumbnail(id, descriptor.hash(), thumbnail),
                        Err(err) => {
                            self.thumbnail_failed
                                .insert(id, descriptor.hash().to_owned());
                            self.status = Some(err);
                        }
                    }
                }
                return self.request_thumbnails();
            }
            Message::Tick => {
                self.purge_sensitive();
                return self.request_thumbnails();
            }
        }
        Task::none()
    }

    fn style(&self) -> Option<cosmic::iced::theme::Style> {
        Some(cosmic::applet::style())
    }
}

fn service_subscription(shared: Arc<Shared>) -> Subscription<Message> {
    Subscription::run_with(ServiceData { shared }, service_stream)
}

struct ServiceData {
    shared: Arc<Shared>,
}

impl std::hash::Hash for ServiceData {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        0u8.hash(state);
    }
}

fn service_stream(
    data: &ServiceData,
) -> std::pin::Pin<Box<dyn futures::Stream<Item = Message> + Send>> {
    let shared = data.shared.clone();
    Box::pin(cosmic::iced::stream::channel(
        16,
        move |mut output: futures::channel::mpsc::Sender<Message>| async move {
            match dbus::serve().await {
                Ok(mut running) => {
                    let _ = output.send(Message::Capturing(running.owned)).await;
                    if !running.owned {
                        while let Some(request) = running.requests.recv().await {
                            if output.send(Message::Ipc(request)).await.is_err() {
                                return;
                            }
                        }
                        return;
                    }
                    let (sender, mut events) = futures::channel::mpsc::channel(1);
                    let image_admission = Executor::shared();
                    watcher::spawn(shared, sender);
                    loop {
                        tokio::select! {
                            event = events.next() => match event {
                                Some(event) => {
                                    let permit = if matches!(&event, ClipEvent::Image { .. }) {
                                        let acquire = image_admission.admit_capture();
                                        tokio::pin!(acquire);
                                        let permit = loop {
                                            tokio::select! {
                                                permit = &mut acquire => match permit {
                                                    Ok(permit) => break permit,
                                                    Err(_) => return,
                                                },
                                                request = running.requests.recv() => match request {
                                                    Some(request) => if output.send(Message::Ipc(request)).await.is_err() { return; },
                                                    None => return,
                                                },
                                            }
                                        };
                                        Some(Arc::new(permit))
                                    } else { None };
                                    if output.send(Message::Clip(event, permit)).await.is_err() {
                                        return;
                                    }
                                }
                                None => return,
                            },
                            request = running.requests.recv() => match request {
                                Some(request) => {
                                    if output.send(Message::Ipc(request)).await.is_err() {
                                        return;
                                    }
                                }
                                None => return,
                            },
                        }
                    }
                }
                Err(err) => {
                    let _ = output.send(Message::Capturing(false)).await;
                    let _ = output
                        .send(Message::Clip(
                            ClipEvent::Failed(format!("session bus unavailable: {err}")),
                            None,
                        ))
                        .await;
                }
            }
        },
    ))
}
