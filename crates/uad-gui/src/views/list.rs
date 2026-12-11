use crate::helpers::button_primary;
use crate::style;
use crate::theme::Theme;
use crate::widgets::navigation_menu::ICONS;
use log::{error, info, warn};
use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::PathBuf;
use uad_core::category::Category;
use uad_core::config::{Config, DeviceSettings, FilterSettings};
use uad_core::sync::{
    AdbError, Phone, User, apply_pkg_state_commands, request_builder, supports_disabling,
    supports_multi_user,
};
use uad_core::uad_lists::{
    Opposite, PackageHashMap, PackageState, Removal, UadList, UadListState, load_debloat_lists,
};
use uad_core::utils::{
    EXPORT_FILE_NAME, NAME, export_selection, fetch_packages, matches_search, open_url,
};

use crate::views::settings::Settings;
use crate::widgets::modal::Modal;
use crate::widgets::package_row::{
    Message as RowMessage, PackageRow, prettify_pkg_id, rating_hint, rating_label, rating_style,
};
use crate::widgets::text;
use iced::widget::scrollable::{Direction, Scrollbar};
use iced::widget::{
    Column, Space, button, checkbox, column, container, pick_list, radio, row, rule, scrollable,
    text_editor, text_input, tooltip,
};
use iced::{Alignment, Element, Length, Renderer, Task, alignment};

#[derive(Debug, Default, Clone)]
pub struct PackageInfo {
    pub i_user: usize,
    pub index: usize,
    pub removal: String,
    pub before_cross_user_states: Vec<(u16, PackageState)>,
    /// State the queued command is trying to reach. Carried along rather than
    /// re-derived at verification time, because the same package can be headed
    /// somewhere different depending on which flow queued it (the row toggle
    /// only ever flips enabled/disabled, while apply-selection honours
    /// `disable_mode`). Unused by the backup-restore path.
    pub wanted_state: PackageState,
    /// Set when the action had to be changed on the way (e.g. an uninstall the
    /// device refused was turned into a disable); shown to the user once the
    /// result is verified.
    pub note: Option<String>,
}

#[derive(Default, Debug, Clone)]
pub enum LoadingState {
    DownloadingList,
    #[default]
    FindingPhones,
    LoadingPackages,
    UpdatingUad,
    Ready,
    RestoringDevice(String),
    FailedToUpdate,
}

#[derive(Default, Debug)]
#[allow(clippy::struct_excessive_bools, reason = "Not a state-machine")]
pub struct List {
    pub loading_state: LoadingState,
    pub uad_lists: PackageHashMap,
    /// packages of all users of the phone
    pub phone_packages: Vec<Vec<PackageRow>>,
    /// `phone_packages` indexes of the selected user (= what you see on screen)
    filtered_packages: Vec<usize>,
    /// Vec of `(user_index, pkg_index)`
    selected_packages: Vec<(usize, usize)>,
    selected_removal: Option<Removal>,
    selected_package_state: Option<PackageState>,
    selected_list: Option<UadList>,
    pub selected_user: Option<User>,
    all_selected: bool,
    pub input_value: String,
    description: String,
    description_content: text_editor::Content,
    selection_modal: bool,
    error_modal: Option<String>,
    export_modal: bool,
    current_package_index: usize,
    is_adb_satisfied: bool,
    copy_confirmation: bool,
    fallback_notifications: Vec<String>,
    /// True while an AI-enrichment batch is in flight (disables the button).
    ai_enriching: bool,
    /// Set once a batch comes back completely empty (proxy down / all failed),
    /// which stops the automatic naming chain for the rest of the session.
    /// Pressing "AI names" clears it. Default `false` = auto-naming is on.
    ai_auto_disabled: bool,
    /// Package ids already sent for enrichment this session, so a name the AI
    /// can't resolve is never automatically retried (and can't loop forever).
    ai_attempted: HashSet<String>,
    /// When true, show only third-party (user-installed) apps.
    user_apps_only: bool,
    /// Last package-row click (index + time), for double-click detection.
    last_package_click: Option<(usize, std::time::Instant)>,
    /// When true, the bottom panel shows an AI conversation instead of the
    /// package description.
    chat_mode: bool,
    /// `phone_packages` index the current chat is about.
    chat_pkg_index: usize,
    /// Conversation history: `(is_user, text)`.
    chat_history: Vec<(bool, String)>,
    /// Current chat input box contents.
    chat_input: String,
    /// True while awaiting an AI reply.
    chat_pending: bool,
    /// Side detail panel is showing `current_package_index`.
    panel_open: bool,
    /// Shift is held (tracked from keyboard events) for range selection.
    shift_held: bool,
    /// Last row whose checkbox was clicked; the start of a Shift+click range.
    selection_anchor: Option<usize>,
    /// Show the list grouped by purpose, with a header per group.
    group_by_purpose: bool,
    /// Groups folded away. Their rows are left out of `filtered_packages`, so
    /// arrow keys, Shift+click and select-all only touch what is on screen.
    collapsed_groups: HashSet<Category>,
    /// `(group, matching rows)` for every non-empty group in display order,
    /// counted before collapsing so a folded header still shows its size.
    group_counts: Vec<(Category, usize)>,
}

/// Width of the side detail panel: roughly a 65–75 character measure.
const PANEL_WIDTH: f32 = 440.0;
/// Id of the package search box, focused by Ctrl+F.
const SEARCH_ID: &str = "packages-search";
/// Id of the package list scrollable, scrolled by the arrow keys.
const PACKAGES_SCROLL_ID: &str = "packages-scroll";

/// Keyboard actions on the Apps screen, sent by the root keyboard subscription.
#[derive(Debug, Clone, Copy)]
pub enum KeyAction {
    FocusSearch,
    Up,
    Down,
    ToggleCurrent,
    Review,
    Escape,
}

#[derive(Debug, Clone)]
pub enum Message {
    LoadUadList(bool),
    LoadPhonePackages((PackageHashMap, UadListState)),
    RestoringDevice(Result<PackageInfo, AdbError>),
    ApplyFilters(Vec<Vec<PackageRow>>),
    DismissFallbackNotifications,
    VerifyAndFallbackFinished(VerifyAndFallbackResult),
    SearchInputChanged(String),
    ToggleAllSelected(bool),
    ListSelected(UadList),
    UserSelected(User),
    RemovalSelected(Removal),
    PackageStateSelected(PackageState),
    ApplyActionOnSelection,
    List(usize, RowMessage),
    VerifyAndFallback(Result<PackageInfo, AdbError>),
    Nothing,
    ModalHide,
    ModalUserSelected(User),
    ModalValidate,
    ClearSelectedPackages,
    ADBSatisfied(bool),
    UpdateFailed,
    GoToUrl(PathBuf),
    ExportSelection,
    SelectionExported(Result<bool, String>),
    DescriptionEdit(text_editor::Action),
    CopyError(String),
    HideCopyConfirmation,
    /// Toggle showing only third-party (user-installed) apps.
    ToggleUserAppsOnly(bool),
    /// Chat: edit the question box.
    ChatInputChanged(String),
    /// Chat: send the current question.
    ChatSend,
    /// Chat: an AI reply arrived (or `None` on failure).
    ChatResponse(Option<String>),
    /// Chat: close the conversation and return to the description view.
    ChatClose,
    /// Chat: forget the stored conversation and ask again from scratch.
    ChatClear,
    /// Drop every filter, showing the device's full package list.
    ClearFilters,
    /// Results of an enrichment batch: `(row_index, package_name, info)`.
    AiEnriched(Vec<(usize, String, uad_core::ai::AiInfo)>),
    /// A keyboard shortcut for this screen.
    Key(KeyAction),
    /// Keyboard modifiers changed (tracks Shift for range selection).
    ModifiersChanged(iced::keyboard::Modifiers),
    /// Open the AI chat about the package in the detail panel.
    OpenChat,
    /// Close the detail panel.
    ClosePanel,
    /// Turn grouping by purpose on or off.
    ToggleGroupByPurpose(bool),
    /// Fold or unfold one purpose group.
    ToggleGroup(Category),
    /// Review dialog: remove by disabling (`true`) or uninstalling (`false`).
    /// Same per-device setting as Settings → "Clear and disable packages".
    ModalDisableMode(bool),
}

/// Packages named per automatic enrichment batch. Bounded so a fresh device
/// (thousands of packages) resolves the visible rows first instead of firing
/// one enormous burst at the proxy.
const AI_AUTO_BATCH: usize = 40;

pub struct SummaryEntry {
    category: Removal,
    discard: u8,
    restore: u8,
}

#[derive(Debug, Clone)]
pub struct VerifyAndFallbackResult {
    pub i_user: usize,
    pub index: usize,
    pub new_state: PackageState,
    pub notification: Option<String>,
    pub error_modal: Option<String>,
}

impl From<Removal> for SummaryEntry {
    fn from(category: Removal) -> Self {
        Self {
            category,
            discard: 0,
            restore: 0,
        }
    }
}

impl List {
    pub fn update(
        &mut self,
        settings: &mut Settings,
        selected_device: &mut Phone,
        list_update_state: &mut UadListState,
        message: Message,
    ) -> Task<Message> {
        match message {
            Message::ModalHide => self.on_modal_hide(),
            Message::ModalValidate => self.on_modal_validate(settings, selected_device),
            Message::RestoringDevice(output) => self.on_restoring_device(output),
            Message::LoadUadList(remote) => self.on_load_uad_list(remote, selected_device),
            Message::LoadPhonePackages(payload) => {
                self.on_load_phone_packages(payload, selected_device, list_update_state)
            }
            Message::ApplyFilters(packages) => self.on_apply_filters(packages),
            Message::DismissFallbackNotifications => self.on_dismiss_fallback_notifications(),
            Message::ToggleAllSelected(selected) => {
                self.on_toggle_all_selected(selected, settings, selected_device)
            }
            Message::SearchInputChanged(letter) => self.on_search_input_changed(letter),
            Message::ListSelected(list) => self.on_list_selected(list),
            Message::RemovalSelected(removal) => self.on_removal_selected(removal),
            Message::PackageStateSelected(state) => self.on_package_state_selected(state),
            Message::List(i, row_msg) => self.on_list_row(i, &row_msg, settings, selected_device),
            Message::ApplyActionOnSelection => self.on_apply_action_on_selection(),
            Message::UserSelected(user) => self.on_user_selected(user),
            Message::VerifyAndFallback(res) => self.on_verify_and_fallback(res, selected_device),
            Message::VerifyAndFallbackFinished(result) => {
                self.on_verify_and_fallback_finished(result)
            }
            Message::ModalUserSelected(user) => {
                self.on_modal_user_selected(user, settings, selected_device, list_update_state)
            }
            Message::ClearSelectedPackages => self.on_clear_selected_packages(),
            Message::ADBSatisfied(result) => self.on_adb_satisfied(result),
            Message::UpdateFailed => self.on_update_failed(),
            Message::GoToUrl(url) => Self::on_go_to_url(url),
            Message::ExportSelection => self.on_export_selection(),
            Message::SelectionExported(res) => self.on_selection_exported(res),
            Message::Nothing => Task::none(),
            Message::DescriptionEdit(action) => self.on_description_edit(action),
            Message::CopyError(err) => self.on_copy_error(err),
            Message::HideCopyConfirmation => self.on_hide_copy_confirmation(),
            Message::ClearFilters => self.on_clear_filters(),
            Message::AiEnriched(results) => self.on_ai_enriched(results),
            Message::ToggleUserAppsOnly(on) => {
                self.user_apps_only = on;
                self.apply_filter_change()
            }
            Message::ChatInputChanged(s) => {
                self.chat_input = s;
                Task::none()
            }
            Message::ChatSend => self.on_chat_send(),
            Message::ChatClear => self.on_chat_clear(),
            Message::ChatResponse(reply) => self.on_chat_response(reply),
            Message::ChatClose => {
                self.chat_mode = false;
                Task::none()
            }
            Message::Key(action) => self.on_key(action, settings, selected_device),
            Message::ModifiersChanged(m) => {
                self.shift_held = m.shift();
                Task::none()
            }
            Message::OpenChat => self.on_open_chat(),
            Message::ClosePanel => {
                self.close_panel();
                Task::none()
            }
            Message::ToggleGroupByPurpose(on) => {
                self.group_by_purpose = on;
                self.apply_filter_change()
            }
            Message::ToggleGroup(cat) => {
                if !self.collapsed_groups.remove(&cat) {
                    self.collapsed_groups.insert(cat);
                }
                Self::filter_package_lists(self);
                Task::none()
            }
            Message::ModalDisableMode(on) => {
                if supports_disabling(selected_device) {
                    settings.device.disable_mode = on;
                    Config::load_configuration_file()
                        .save_device_settings(settings.device.clone(), settings.general.clone());
                }
                Task::none()
            }
        }
    }

    fn close_panel(&mut self) {
        self.panel_open = false;
        self.chat_mode = false;
        let i_user = self.selected_user.unwrap_or_default().index;
        if let Some(p) = self
            .phone_packages
            .get_mut(i_user)
            .and_then(|pkgs| pkgs.get_mut(self.current_package_index))
        {
            p.current = false;
        }
    }

    fn on_open_chat(&mut self) -> Task<Message> {
        if !self.panel_open {
            return Task::none();
        }
        let i_package = self.current_package_index;
        let new_chat = !self.chat_mode || self.chat_pkg_index != i_package;
        self.chat_mode = true;
        self.chat_pkg_index = i_package;
        if new_chat {
            self.chat_history.clear();
            self.chat_input.clear();
            return self.open_chat();
        }
        Task::none()
    }

    fn on_key(
        &mut self,
        action: KeyAction,
        settings: &Settings,
        selected_device: &mut Phone,
    ) -> Task<Message> {
        let modal_open = self.selection_modal || self.export_modal || self.error_modal.is_some();
        match action {
            KeyAction::Escape => {
                if modal_open {
                    self.on_modal_hide()
                } else if self.chat_mode {
                    self.chat_mode = false;
                    Task::none()
                } else {
                    self.close_panel();
                    Task::none()
                }
            }
            // The chat box is a text input that doesn't capture arrows or Space,
            // so plain keys would yank the panel away mid-question.
            _ if modal_open
                || self.chat_mode
                || !matches!(self.loading_state, LoadingState::Ready) =>
            {
                Task::none()
            }
            KeyAction::FocusSearch => iced::widget::operation::focus(SEARCH_ID),
            KeyAction::Review => {
                if self.selected_packages.is_empty() {
                    Task::none()
                } else {
                    self.on_apply_action_on_selection()
                }
            }
            KeyAction::ToggleCurrent => {
                if !self.panel_open {
                    return Task::none();
                }
                let i_user = self.selected_user.unwrap_or_default().index;
                let Some(selected) = self
                    .phone_packages
                    .get(i_user)
                    .and_then(|pkgs| pkgs.get(self.current_package_index))
                    .map(|p| p.selected)
                else {
                    return Task::none();
                };
                self.set_selected(
                    self.current_package_index,
                    !selected,
                    settings,
                    selected_device,
                );
                Task::none()
            }
            KeyAction::Up | KeyAction::Down => {
                let len = self.filtered_packages.len();
                if len == 0 {
                    return Task::none();
                }
                let pos = self
                    .filtered_packages
                    .iter()
                    .position(|&i| i == self.current_package_index)
                    .filter(|_| self.panel_open);
                let new_pos = match (pos, action) {
                    (None, KeyAction::Up) => len - 1,
                    (None, _) => 0,
                    (Some(p), KeyAction::Up) => p.saturating_sub(1),
                    (Some(p), _) => (p + 1).min(len - 1),
                };
                if pos == Some(new_pos) {
                    return Task::none();
                }
                let i_package = self.filtered_packages[new_pos];
                let task = self.on_list_row(
                    i_package,
                    &RowMessage::PackagePressed,
                    settings,
                    selected_device,
                );
                // Arrow keys are never a double-click.
                self.last_package_click = None;
                #[expect(clippy::cast_precision_loss, reason = "row counts are small")]
                let y = if len > 1 {
                    new_pos as f32 / (len - 1) as f32
                } else {
                    0.0
                };
                Task::batch([
                    task,
                    iced::widget::operation::snap_to(
                        PACKAGES_SCROLL_ID,
                        iced::widget::scrollable::RelativeOffset {
                            x: None,
                            y: Some(y),
                        },
                    ),
                ])
            }
        }
    }

    /// Question fired automatically when the chat panel opens — the one users
    /// would type anyway.
    const OPENING_QUESTION: &'static str =
        "What is this app for, and can uninstalling it break anything?";

    /// Package the chat panel is currently about.
    fn chat_package_name(&self) -> Option<String> {
        let i_user = self.selected_user.unwrap_or_default().index;
        self.phone_packages
            .get(i_user)
            .and_then(|pkgs| pkgs.get(self.chat_pkg_index))
            .map(|pkg| pkg.name.clone())
    }

    /// Open the conversation for the current package, replaying the stored
    /// thread when there is one. Only a package never asked about costs a
    /// round-trip; everything else is already known.
    fn open_chat(&mut self) -> Task<Message> {
        let Some(pkg_name) = self.chat_package_name() else {
            return Task::none();
        };
        let stored = uad_core::ai::cached_chat(&pkg_name);
        if stored.is_empty() {
            return self.send_chat_question(Self::OPENING_QUESTION);
        }
        self.chat_history = stored
            .into_iter()
            .map(|turn| (turn.from_user, turn.text))
            .collect();
        Task::none()
    }

    /// Throw away the stored conversation and start it again from scratch —
    /// the way to get a fresh answer when the cached one looks wrong.
    fn on_chat_clear(&mut self) -> Task<Message> {
        if let Some(pkg_name) = self.chat_package_name() {
            uad_core::ai::clear_chat(&pkg_name);
        }
        self.chat_history.clear();
        self.chat_input.clear();
        if self.chat_pending {
            // A reply is still in flight; it would be written back as if it
            // belonged to the cleared thread. Let it land in an empty history.
            return Task::none();
        }
        self.send_chat_question(Self::OPENING_QUESTION)
    }

    /// Persist the thread so reopening this package doesn't re-ask anything.
    fn save_chat_history(&self) {
        if let Some(pkg_name) = self.chat_package_name() {
            uad_core::ai::save_chat(
                &pkg_name,
                self.chat_history
                    .iter()
                    .map(|(from_user, text)| uad_core::ai::ChatTurn {
                        from_user: *from_user,
                        text: text.clone(),
                    })
                    .collect(),
            );
        }
    }

    fn on_chat_send(&mut self) -> Task<Message> {
        let question = self.chat_input.trim().to_string();
        self.chat_input.clear();
        self.send_chat_question(&question)
    }

    /// Send an explicit question about the current chat package (used both by the
    /// input box and by the auto-question fired when the chat first opens).
    fn send_chat_question(&mut self, question: &str) -> Task<Message> {
        let question = question.trim().to_string();
        if question.is_empty() || self.chat_pending {
            return Task::none();
        }
        let i_user = self.selected_user.unwrap_or_default().index;
        let Some(pkg) = self.phone_packages[i_user].get(self.chat_pkg_index) else {
            return Task::none();
        };

        // Build context from only the fields we actually trust. The package id
        // is the primary evidence — misleading "(unknown)"/placeholder lines are
        // omitted so the model recognizes the id instead of being told it's
        // unknown (which caused both "no idea" answers and hallucinations).
        let is_placeholder =
            pkg.description.is_empty() || pkg.description.starts_with("[No description]");
        let mut context = format!(
            "Package id: {}\nType: {}",
            pkg.name,
            if pkg.is_system {
                "system app"
            } else {
                "user-installed app"
            },
        );
        if !pkg.friendly_name.is_empty() {
            let _ = write!(context, "\nApp name: {}", pkg.friendly_name);
        }
        if !is_placeholder {
            let _ = write!(context, "\nKnown description: {}", pkg.description);
        }
        // The removal tier is only meaningful for curated (listed) packages;
        // for user apps it is just "Unlisted" and misleads the model.
        if pkg.removal != Removal::Unlisted {
            let _ = write!(context, "\nUAD removal tier: {}", pkg.removal);
        }

        // Fold prior turns + the new question into a single prompt.
        let mut convo = String::new();
        for (is_user, text) in &self.chat_history {
            convo.push_str(if *is_user { "User: " } else { "Assistant: " });
            convo.push_str(text);
            convo.push('\n');
        }
        let prompt = format!(
            "Help the user decide whether to remove this Android package from their device.\n\n\
             {context}\n\n\
             Identify the app from its package id — the reverse-domain id is strong evidence \
             (e.g. com.netflix.ninja = Netflix on Android TV; com.amazon.* = an Amazon app). \
             Explain what the app is and what removing it would affect.\n\n\
             {convo}User: {question}\nAssistant:"
        );

        self.chat_history.push((true, question));
        self.chat_pending = true;

        Task::perform(
            async move {
                uad_core::ai::chat(
                    "You are a concise, practical Android package expert helping a user decide \
                     whether to remove an app. Identify apps from their package id and reverse-domain \
                     vendor. If a package id is genuinely obscure, say what can be inferred from the \
                     vendor/domain and state plainly that the specifics are uncertain — never invent \
                     features, permissions, or behavior you are not sure of. Warn clearly if removal \
                     could break core device functionality. Prefer 1-4 sentences.",
                    &prompt,
                )
            },
            Message::ChatResponse,
        )
    }

    fn on_chat_response(&mut self, reply: Option<String>) -> Task<Message> {
        self.chat_pending = false;
        let Some(text) = reply else {
            self.chat_history.push((
                false,
                "⚠ AI unavailable (is the mcp-ai-proxy running on :6500?).".to_string(),
            ));
            return Task::none();
        };
        self.chat_history.push((false, text));
        self.save_chat_history();
        Task::none()
    }

    /// Kick off AI enrichment for every currently-filtered package that has no
    /// Packages in the current view still showing a derived placeholder name,
    /// excluding ids already sent for enrichment this session.
    fn unnamed_filtered_packages(&self, limit: usize) -> Vec<(usize, String)> {
        let i_user = self.selected_user.unwrap_or_default().index;
        self.filtered_packages
            .iter()
            .filter_map(|&i| {
                let p = self.phone_packages.get(i_user)?.get(i)?;
                // Entries cached before categories existed have a name but
                // no AI category yet.
                ((p.friendly_name.is_empty() || !p.ai_category)
                    && !self.ai_attempted.contains(&p.name))
                .then(|| (i, p.name.clone()))
            })
            .take(limit)
            .collect()
    }

    fn start_enrich_batch(&mut self, targets: Vec<(usize, String)>) -> Task<Message> {
        for (_, name) in &targets {
            self.ai_attempted.insert(name.clone());
        }
        self.ai_enriching = true;
        Task::perform(Self::ai_enrich_task(targets), Message::AiEnriched)
    }

    /// Enrich the packages the user is currently looking at, without being
    /// asked. Runs in bounded batches and re-arms itself from
    /// [`Self::on_ai_enriched`] until the visible list has no placeholder names
    /// left, so browsing a long list resolves progressively instead of in one
    /// giant burst. Results are cached on disk, so this costs one call per
    /// package ever; with no proxy reachable the first batch returns nothing and
    /// the chain stops.
    fn maybe_auto_enrich(&mut self) -> Task<Message> {
        if self.ai_auto_disabled || self.ai_enriching {
            return Task::none();
        }
        let targets = self.unnamed_filtered_packages(AI_AUTO_BATCH);
        if targets.is_empty() {
            return Task::none();
        }
        self.start_enrich_batch(targets)
    }

    /// Blocking network work, run off the UI (mirrors `load_packages`).
    /// Enriches up to 6 packages concurrently and keeps the row index alongside
    /// each result so the handler can update the right row.
    #[expect(
        clippy::unused_async,
        reason = "matches load_packages call-site pattern"
    )]
    async fn ai_enrich_task(
        targets: Vec<(usize, String)>,
    ) -> Vec<(usize, String, uad_core::ai::AiInfo)> {
        let names: Vec<String> = targets.iter().map(|(_, n)| n.clone()).collect();
        let enriched = uad_core::ai::enrich_batch(&names, 6);
        targets
            .into_iter()
            .filter_map(|(idx, name)| enriched.get(&name).map(|info| (idx, name, info.clone())))
            .collect()
    }

    fn on_ai_enriched(
        &mut self,
        results: Vec<(usize, String, uad_core::ai::AiInfo)>,
    ) -> Task<Message> {
        self.ai_enriching = false;
        // A batch where nothing came back means the proxy is unreachable (or
        // rejecting us). Stop the automatic chain rather than hammering it once
        // per batch; the "AI names" button re-arms it.
        if results.is_empty() {
            self.ai_auto_disabled = true;
            return Task::none();
        }
        let i_user = self.selected_user.unwrap_or_default().index;
        // Persist to the on-disk cache so this cost is paid only once.
        let mut cache = uad_core::ai::load_cache();
        for (idx, name, info) in results {
            if let Some(row) = self.phone_packages[i_user].get_mut(idx) {
                row.apply_ai_category(&info.category);
                if !info.friendly_name.is_empty() {
                    row.friendly_name.clone_from(&info.friendly_name);
                }
                if !info.description.is_empty()
                    && (row.description.is_empty()
                        || row.description.starts_with("[No description]"))
                {
                    row.description.clone_from(&info.description);
                    // Refresh the description panel if this is the open package.
                    if idx == self.current_package_index {
                        self.description = row.description.clone();
                        self.description_content =
                            text_editor::Content::with_text(&row.description);
                    }
                }
            }
            // Enrichment never produces a conversation, so carry any stored one
            // across rather than dropping it.
            let chat = cache
                .get(&name)
                .map(|cached| cached.chat.clone())
                .unwrap_or_default();
            cache.insert(name, uad_core::ai::AiInfo { chat, ..info });
        }
        uad_core::ai::save_cache(&cache);
        Self::filter_package_lists(self);
        // Keep going while the visible list still has placeholder names.
        self.maybe_auto_enrich()
    }

    // Handle verification completion on the UI thread after async work
    fn on_verify_and_fallback_finished(
        &mut self,
        result: VerifyAndFallbackResult,
    ) -> Task<Message> {
        let package = &mut self.phone_packages[result.i_user][result.index];
        if let Some(notification) = result.notification {
            self.fallback_notifications.push(notification);
        }
        if let Some(err) = result.error_modal {
            self.error_modal = Some(err);
        }
        package.state = result.new_state;
        package.selected = false;
        self.selected_packages
            .retain(|&x| x.1 != result.index && x.0 != result.i_user);
        Self::filter_package_lists(self);
        Task::none()
    }

    /// Builds the main view for the app list interface
    pub fn view(
        &self,
        settings: &Settings,
        selected_device: &Phone,
    ) -> Element<'_, Message, Theme, Renderer> {
        match &self.loading_state {
            LoadingState::DownloadingList => waiting_view(
                &format!("Downloading latest {NAME} lists from GitHub. Please wait..."),
                Some(button("No internet?").on_press(Message::LoadUadList(false))),
                style::Text::Default,
            ),
            LoadingState::FindingPhones => {
                if self.is_adb_satisfied {
                    waiting_view("Finding connected devices...", None, style::Text::Default)
                } else {
                    waiting_view(
                        "ADB is not installed on your system, install ADB and relaunch application.",
                        Some(button("Read on how to get started.")
                    .on_press(Message::GoToUrl(PathBuf::from(
                        "https://github.com/Universal-Debloater-Alliance/universal-android-debloater-next-generation/wiki/Getting-started",
                    )))),
                        style::Text::Danger,
                    )
                }
            }
            LoadingState::LoadingPackages => waiting_view(
                "Pulling packages from the device. Please wait...",
                None,
                style::Text::Default,
            ),
            LoadingState::UpdatingUad => waiting_view(
                &format!("Updating {NAME}. Please wait..."),
                None,
                style::Text::Default,
            ),
            LoadingState::RestoringDevice(device) => waiting_view(
                &format!("Restoring device: {device}"),
                None,
                style::Text::Default,
            ),
            LoadingState::Ready => self.ready_view(settings, selected_device),
            LoadingState::FailedToUpdate => waiting_view(
                "Failed to download update",
                Some(button("Go back").on_press(Message::LoadUadList(false))),
                style::Text::Danger,
            ),
        }
    }

    fn control_panel(&self, selected_device: &Phone) -> Element<'_, Message, Theme, Renderer> {
        let search_packages = text_input("Search… (Ctrl+F)", &self.input_value)
            .id(SEARCH_ID)
            // Captures Enter, so typing a search never opens the review dialog.
            .on_submit(Message::Nothing)
            .width(Length::Fill)
            .on_input(Message::SearchInputChanged)
            .padding([5, 10]);

        let select_all_checkbox = checkbox(self.all_selected)
            .on_toggle(Message::ToggleAllSelected)
            .size(20)
            .style(style::CheckBox::SettingsEnabled)
            .spacing(0); // no label, so remove space entirely

        let col_sel_all = row![
            tooltip(
                select_all_checkbox,
                if self.all_selected {
                    "Deselect all"
                } else {
                    "Select all"
                },
                tooltip::Position::Top,
            )
            .style(style::Container::Tooltip)
            .gap(4)
        ]
        .padding(8);

        let user_picklist = pick_list(
            selected_device.user_list.clone(),
            self.selected_user,
            Message::UserSelected,
        )
        .width(85);

        let list_picklist =
            pick_list(UadList::ALL, self.selected_list, Message::ListSelected).width(96);

        let package_state_picklist = pick_list(
            PackageState::ALL,
            self.selected_package_state,
            Message::PackageStateSelected,
        )
        .width(120);

        let removal_picklist = pick_list(
            Removal::ALL,
            self.selected_removal,
            Message::RemovalSelected,
        )
        .width(150);

        // Show only third-party (user-installed) apps, e.g. Netflix.
        let user_apps_toggle = row![
            checkbox(self.user_apps_only)
                .on_toggle(Message::ToggleUserAppsOnly)
                .size(20)
                .style(style::CheckBox::SettingsEnabled)
                .spacing(4),
            text("User apps").size(14),
        ]
        .spacing(4)
        .align_y(Alignment::Center);

        let group_toggle = row![
            checkbox(self.group_by_purpose)
                .on_toggle(Message::ToggleGroupByPurpose)
                .size(20)
                .style(style::CheckBox::SettingsEnabled)
                .spacing(4),
            text("Group by purpose").size(14),
        ]
        .spacing(4)
        .align_y(Alignment::Center);

        // Drops every filter at once, showing the device's full package list.
        // Greyed out when nothing is filtered, so it doubles as an indicator of
        // whether what you see is the whole picture.
        let clear_filters_button = {
            let btn = button(text("Clear filters")).padding([5, 10]);
            if self.has_active_filters() {
                btn.on_press(Message::ClearFilters)
                    .style(style::Button::Primary)
            } else {
                btn
            }
        };

        let mut controls = row![
            col_sel_all,
            search_packages,
            user_picklist,
            removal_picklist,
            package_state_picklist,
            list_picklist,
            user_apps_toggle,
            group_toggle,
            clear_filters_button,
        ];
        // Background AI naming has no button of its own any more, so surface it
        // here while a batch is in flight.
        if self.ai_enriching {
            controls = controls.push(text("Naming…").size(14).style(style::Text::Commentary));
        }

        controls
            .width(Length::Fill)
            .align_y(Alignment::Center)
            .spacing(6)
            .padding(iced::Padding {
                top: 0.0,
                right: 16.0,
                bottom: 0.0,
                left: 0.0,
            })
            .into()
    }

    /// Details and one-click actions for the current package.
    #[allow(
        clippy::too_many_lines,
        reason = "Flat widget tree; splitting hides the layout"
    )]
    fn detail_panel(
        &self,
        settings: &Settings,
        selected_device: &Phone,
    ) -> Element<'_, Message, Theme, Renderer> {
        let i_user = self.selected_user.unwrap_or_default().index;
        let i_package = self.current_package_index;
        let Some(pkg) = self
            .phone_packages
            .get(i_user)
            .and_then(|pkgs| pkgs.get(i_package))
        else {
            return Space::new().into();
        };

        let display_name = if pkg.friendly_name.is_empty() {
            prettify_pkg_id(&pkg.name)
        } else {
            pkg.friendly_name.clone()
        };
        let state_label = match pkg.state {
            PackageState::Enabled => "Enabled",
            PackageState::Disabled => "Disabled",
            PackageState::Uninstalled => "Uninstalled",
            PackageState::All => "",
        };
        let header = row![
            column![
                text(display_name).size(20),
                text(&pkg.name).size(12).style(style::Text::Commentary),
            ]
            .spacing(2)
            .width(Length::Fill),
            tooltip(
                button(text("Close"))
                    .padding([4, 10])
                    .style(style::Button::Primary)
                    .on_press(Message::ClosePanel),
                "Esc",
                tooltip::Position::Left,
            )
            .style(style::Container::Tooltip)
            .gap(4),
        ]
        .align_y(Alignment::Start);

        let facts = row![
            tooltip(
                text(rating_label(pkg.removal))
                    .size(14)
                    .style(rating_style(pkg.removal)),
                text(rating_hint(pkg.removal)).size(14),
                tooltip::Position::Bottom,
            )
            .style(style::Container::Tooltip)
            .gap(6),
            text("·").style(style::Text::Commentary),
            text(pkg.list.as_str()).size(14),
            text("·").style(style::Text::Commentary),
            text(state_label).size(14),
            text("·").style(style::Text::Commentary),
            text(pkg.category.label()).size(14),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let unlocked = pkg.is_unlocked(settings);
        let select_btn = {
            let label = if pkg.selected { "Unselect" } else { "Select" };
            let btn = button(text(label)).padding([4, 10]);
            if unlocked {
                btn.style(style::Button::Primary).on_press(Message::List(
                    i_package,
                    RowMessage::ToggleSelection(!pkg.selected),
                ))
            } else {
                btn
            }
        };
        let mut actions = row![
            tooltip(select_btn, "Space", tooltip::Position::Bottom)
                .style(style::Container::Tooltip)
                .gap(4)
        ]
        .spacing(6);
        if pkg.is_toggleable(settings, selected_device) {
            let label = if pkg.state == PackageState::Enabled {
                "Disable now"
            } else {
                "Enable now"
            };
            actions = actions.push(
                button(text(label))
                    .padding([4, 10])
                    .style(style::Button::Primary)
                    .on_press(Message::List(i_package, RowMessage::ToggleState)),
            );
        }
        actions = actions.push(
            button(text("Ask AI"))
                .padding([4, 10])
                .style(style::Button::Primary)
                .on_press(Message::OpenChat),
        );

        let description_scroll =
            scrollable(text_editor(&self.description_content).on_action(Message::DescriptionEdit))
                .height(Length::Fill)
                .style(style::Scrollable::Description);

        let hint = if unlocked {
            "↑/↓ move · Space select · Enter review · Esc close"
        } else {
            "Unsafe: locked. Allow it in Settings → expert mode."
        };

        container(
            column![
                header,
                facts,
                actions,
                description_scroll,
                text(hint).size(12).style(style::Text::Commentary),
            ]
            .spacing(10),
        )
        .padding(10)
        .height(Length::Fill)
        .width(PANEL_WIDTH)
        .style(style::Container::Frame)
        .into()
    }

    #[allow(
        clippy::too_many_lines,
        reason = "Complex layout; further refactor later"
    )]
    fn ready_view(
        &self,
        settings: &Settings,
        selected_device: &Phone,
    ) -> Element<'_, Message, Theme, Renderer> {
        let rows = &self.phone_packages[self.selected_user.unwrap_or_default().index];
        let row_view = |i: usize| {
            rows[i]
                .view(settings, selected_device, self.panel_open)
                .map(move |msg| Message::List(i, msg))
        };
        let packages = if self.group_by_purpose {
            // One header per group, then its rows. `filtered_packages` is
            // already sorted by group with folded groups left out.
            let mut visible = self.filtered_packages.iter().copied().peekable();
            self.group_counts
                .iter()
                .fold(column![].spacing(6), |mut col, &(cat, count)| {
                    let folded = self.collapsed_groups.contains(&cat);
                    let arrow = if folded { "▸" } else { "▾" };
                    col = col.push(
                        button(text(format!("{arrow} {}  ({count})", cat.label())).size(16))
                            .width(Length::Fill)
                            .padding([6, 10])
                            .style(style::Button::Primary)
                            .on_press(Message::ToggleGroup(cat)),
                    );
                    while let Some(i) = visible.next_if(|&i| rows[i].category == cat) {
                        col = col.push(row_view(i));
                    }
                    col
                })
        } else {
            self.filtered_packages
                .iter()
                .fold(column![].spacing(6), |col, &i| col.push(row_view(i)))
        };

        let packages_scrollable = scrollable(packages)
            .id(PACKAGES_SCROLL_ID)
            .height(Length::Fill)
            .width(Length::Fill)
            .style(style::Scrollable::Packages);

        // Side panel for the current package: details and actions, or an AI
        // conversation about it ("Ask AI", or double-click a row).
        let description_panel: Element<'_, Message, Theme, Renderer> = if self.chat_mode {
            let i_user = self.selected_user.unwrap_or_default().index;
            let pkg_name = self
                .phone_packages
                .get(i_user)
                .and_then(|pkgs| pkgs.get(self.chat_pkg_index))
                .map(|p| {
                    if p.friendly_name.is_empty() {
                        p.name.clone()
                    } else {
                        p.friendly_name.clone()
                    }
                })
                .unwrap_or_default();

            let header = row![
                text(format!("Ask AI about: {pkg_name}")).style(style::Text::Default),
                Space::new().width(Length::Fill),
                tooltip(
                    button(text("Clear"))
                        .padding([2, 8])
                        .on_press(Message::ChatClear),
                    "Forget this conversation and ask again",
                    tooltip::Position::Top,
                )
                .style(style::Container::Tooltip)
                .gap(4),
                button(text("Back"))
                    .padding([2, 8])
                    .on_press(Message::ChatClose),
            ]
            .spacing(6)
            .align_y(Alignment::Center);

            let mut msgs = column![].spacing(6).padding([4, 0]);
            if self.chat_history.is_empty() {
                msgs = msgs.push(
                    text(
                        "Ask a question to help you decide — e.g. \"What breaks if I remove this?\" \
                         or \"Do I need this if I don't use Google Assistant?\"",
                    )
                    .style(style::Text::Commentary),
                );
            }
            for (is_user, body) in &self.chat_history {
                let prefix = if *is_user { "You: " } else { "AI: " };
                let line = text(format!("{prefix}{body}")).style(if *is_user {
                    style::Text::Default
                } else {
                    style::Text::Commentary
                });
                msgs = msgs.push(line);
            }
            if self.chat_pending {
                msgs = msgs.push(text("AI: …thinking").style(style::Text::Commentary));
            }

            // Anchored to the bottom so a new reply is on screen as it lands,
            // instead of leaving the user scrolled to the top of the answer.
            let history_scroll = scrollable(msgs)
                .height(Length::Fill)
                .anchor_bottom()
                .style(style::Scrollable::Description);

            // Enter sends; no button, like a terminal prompt.
            let input_row = text_input("Ask a question…", &self.chat_input)
                .on_input(Message::ChatInputChanged)
                .on_submit(Message::ChatSend)
                .padding([5, 10]);

            container(column![header, history_scroll, input_row].spacing(6))
                .padding(10)
                .height(Length::Fill)
                .width(PANEL_WIDTH)
                .style(style::Container::Frame)
                .into()
        } else {
            self.detail_panel(settings, selected_device)
        };

        let list_area: Element<'_, Message, Theme, Renderer> = if self.panel_open {
            row![packages_scrollable, description_panel]
                .spacing(10)
                .height(Length::Fill)
                .into()
        } else {
            packages_scrollable.into()
        };

        let review_selection = {
            let tmp_widget = text(format!(
                "Review selection ({})",
                self.selected_packages.len()
            ));
            if self.selected_packages.is_empty() {
                button(tmp_widget).padding([5, 10])
            } else {
                button_primary(tmp_widget).on_press(Message::ApplyActionOnSelection)
            }
        };

        let mut export_selection = button(text(format!(
            "Export current selection ({})",
            self.selected_packages.len()
        )))
        .padding([5, 10]);
        if !self.selected_packages.is_empty() {
            export_selection = export_selection
                .on_press(Message::ExportSelection)
                .style(style::Button::Primary);
        }
        // lock
        let export_selection = export_selection;

        let action_row = row![
            export_selection,
            Space::new().width(Length::Fill).height(Length::Shrink),
            review_selection
        ]
        .width(Length::Fill)
        .spacing(10)
        .align_y(Alignment::Center);

        let unavailable = container(
                    column![
                        text("ADB is not authorized to access this user!").size(20)
                            .style(style::Text::Danger),
                        text("The most likely reason is that it is the user of your work profile (also called Secure Folder on Samsung devices). There's really no solution, other than completely disabling your work profile in your device settings.")
                            .style(style::Text::Commentary)
                            .align_x(alignment::Horizontal::Center),
                    ]
                    .spacing(6)
                    .align_x(Alignment::Center)
                )
                .padding(10)
                .center_x(Length::Shrink)
                .style(style::Container::BorderedFrame);

        let control_panel = self.control_panel(selected_device);

        // Fallback notifications area
        let notifications_area: Element<'_, Message, Theme, Renderer> =
            if self.fallback_notifications.is_empty() {
                Space::new().into()
            } else {
                let notification_texts: Vec<_> = self
                    .fallback_notifications
                    .iter()
                    .map(|msg| text(msg).style(style::Text::Commentary).into())
                    .collect();

                container(
                    column![
                        text("Fallback Actions Performed:").style(style::Text::Default),
                        column(notification_texts).spacing(4),
                        row![
                            Space::new().width(Length::Fill).height(Length::Shrink),
                            button(text("Dismiss"))
                                .on_press(Message::DismissFallbackNotifications)
                                .style(style::Button::Primary)
                                .padding([4, 10]),
                        ]
                    ]
                    .spacing(6),
                )
                .padding(8)
                .style(style::Container::BorderedFrame)
                .into()
            };

        let content = if selected_device.user_list.is_empty()
            || match self.selected_user {
                Some(u) => !self.phone_packages[u.index].is_empty(),
                // If no user has been selected,
                // then it could be considered as "equivalent"
                // to the case where the `user_list` is empty?
                // However, this is inconsistent,
                // because other parts of the code simply use a `default` `User`.
                None => true,
            } {
            column![control_panel, notifications_area, list_area, action_row,]
        } else {
            column![
                control_panel,
                notifications_area,
                container(unavailable)
                    .height(Length::Fill)
                    .center_y(Length::Fill),
            ]
        }
        .width(Length::Fill)
        .spacing(10)
        .align_x(Alignment::Center);

        if self.selection_modal {
            return Modal::new(
                content.padding(10),
                self.apply_selection_modal(
                    selected_device,
                    settings,
                    &self.phone_packages[self.selected_user.unwrap_or_default().index],
                ),
            )
            .on_blur(Message::ModalHide)
            .into();
        }

        if self.export_modal {
            let title = container(row![text("Success").size(24)].align_y(Alignment::Center))
                .width(Length::Fill)
                .style(style::Container::Frame)
                .padding([10, 0])
                .center_y(Length::Shrink)
                .center_x(Length::Shrink);

            let text_box = row![
                text(format!("Exported current selection into file.\nFile is exported in same directory where {NAME} is located.")).width(Length::Fill),
            ].padding(20);

            let file_row = row![text(EXPORT_FILE_NAME).style(style::Text::Commentary)].padding(20);

            let modal_btn_row = row![
                Space::new().width(Length::Fill).height(Length::Shrink),
                button(text("Close").width(Length::Shrink))
                    .width(Length::Shrink)
                    .on_press(Message::ModalHide),
                Space::new().width(Length::Fill).height(Length::Shrink),
            ];

            let ctn = container(column![title, text_box, file_row, modal_btn_row])
                .height(Length::Shrink)
                .width(500)
                .padding(10)
                .style(style::Container::Frame);

            return Modal::new(content.padding(10), ctn)
                .on_blur(Message::ModalHide)
                .into();
        }

        if let Some(err) = &self.error_modal {
            error_view(err, content, self.copy_confirmation).into()
        } else {
            container(content).height(Length::Fill).padding(10).into()
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "Modal construction is verbose by nature"
    )]
    fn apply_selection_modal(
        &self,
        device: &Phone,
        settings: &Settings,
        packages: &[PackageRow],
    ) -> Element<'_, Message, Theme, Renderer> {
        const PACK_NO_USER_MSG: &str = "`selected_packages` implies a user must be selected";

        // 5 element slice is cheap
        let mut summaries = Removal::CATEGORIES.map(SummaryEntry::from);
        for p in packages.iter().filter(|p| p.selected) {
            let summary = &mut summaries[p.removal as usize];
            match p.state {
                PackageState::Uninstalled | PackageState::Disabled => summary.restore += 1,
                _ => summary.discard += 1,
            }
        }

        let radio_btn_users = device.user_list.iter().filter(|&u| !u.protected).fold(
            row![].spacing(10),
            |row, &user| {
                row.push(
                    radio(
                        format!("{}", user.clone()),
                        user,
                        self.selected_user,
                        Message::ModalUserSelected,
                    )
                    .size(24),
                )
            },
        );

        let title_ctn =
            container(row![text("Review your selection").size(24)].align_y(Alignment::Center))
                .width(Length::Fill)
                .style(style::Container::Frame)
                .padding([10, 0])
                .center_y(Length::Shrink)
                .center_x(Length::Fill);

        let users_ctn = container(radio_btn_users)
            .padding(10)
            .center_x(Length::Shrink)
            .style(style::Container::Frame);

        let explaination_ctn = container(
            row![
                text("The action for the selected user will be applied to all other users")
                    .style(style::Text::Danger),
                tooltip(
                    text("\u{EA0C}")
                        .font(ICONS)
                        .width(22)
                        .align_x(alignment::Horizontal::Center)
                        .style(style::Text::Commentary),
                    "Let's say you choose user 0. If a selected package on user 0\n\
                        is set to be uninstalled and if this same package is disabled on user 10,\n\
                        then the package on both users will be uninstalled.",
                    tooltip::Position::Top,
                )
                .gap(20)
                .padding(10)
                .style(style::Container::Tooltip)
            ]
            .spacing(10),
        )
        .center_x(Length::Shrink)
        .padding(10)
        .style(style::Container::BorderedFrame);

        let modal_btn_row = row![
            button(text("Cancel")).on_press(Message::ModalHide),
            Space::new().width(Length::Fill),
            button(text("Apply")).on_press(Message::ModalValidate),
        ]
        .padding(iced::Padding {
            top: 0.0,
            right: 15.0,
            bottom: 10.0,
            left: 10.0,
        });

        // Only the rating groups that actually have something selected.
        let recap_view = summaries
            .iter()
            .filter(|r| r.discard > 0 || r.restore > 0)
            .fold(column![].spacing(6).width(Length::Fill), |col, r| {
                col.push(recap(settings, r))
            });

        // How enabled packages get removed, decided here instead of only in
        // Settings. Shown only when something is about to be removed.
        let removes_something = summaries.iter().any(|r| r.discard > 0);
        let mode_row: Element<'_, Message, Theme, Renderer> =
            if removes_something && supports_disabling(device) {
                container(
                    row![
                        text("Remove by:"),
                        radio(
                            "Disabling (easiest to undo)",
                            true,
                            Some(settings.device.disable_mode),
                            Message::ModalDisableMode,
                        )
                        .size(18),
                        radio(
                            "Uninstalling",
                            false,
                            Some(settings.device.disable_mode),
                            Message::ModalDisableMode,
                        )
                        .size(18),
                    ]
                    .spacing(20)
                    .align_y(Alignment::Center),
                )
                .padding([0, 20])
                .into()
            } else {
                Space::new().into()
            };

        let selected_pkgs_ctn = container(
            container(
                scrollable(
                    container(
                        if self
                            .selected_packages
                            .iter()
                            .any(|s| s.0 == self.selected_user.expect(PACK_NO_USER_MSG).index)
                        {
                            self.selected_packages
                                .iter()
                                .filter(|s| {
                                    s.0 == self.selected_user.expect(PACK_NO_USER_MSG).index
                                })
                                .fold(
                                    column![].spacing(6).width(Length::Shrink),
                                    |col, selection| {
                                        col.push(
                                            row![
                                                row![text(
                                                    self.phone_packages[selection.0][selection.1]
                                                        .removal
                                                        .to_string()
                                                )]
                                                .width(120),
                                                row![text(
                                                    self.phone_packages[selection.0][selection.1]
                                                        .list
                                                        .to_string()
                                                )]
                                                .width(55),
                                                row![text(
                                                    self.phone_packages[selection.0][selection.1]
                                                        .name
                                                        .clone()
                                                ),]
                                                .width(540),
                                                row![match self.phone_packages[selection.0]
                                                    [selection.1]
                                                    .state
                                                {
                                                    PackageState::Enabled =>
                                                        if settings.device.disable_mode {
                                                            text("Disable")
                                                                .style(style::Text::Danger)
                                                        } else {
                                                            text("Uninstall")
                                                                .style(style::Text::Danger)
                                                        },
                                                    PackageState::Disabled =>
                                                        text("Enable").style(style::Text::Ok),
                                                    PackageState::Uninstalled =>
                                                        text("Restore").style(style::Text::Ok),
                                                    PackageState::All => text("Impossible")
                                                        .style(style::Text::Danger),
                                                },]
                                                .width(70),
                                            ]
                                            .width(Length::Shrink)
                                            .spacing(20),
                                        )
                                    },
                                )
                        } else {
                            column![text("No packages selected for this user")]
                                .align_x(Alignment::Center)
                                .width(Length::Fill)
                        },
                    )
                    .padding(10)
                    .width(Length::Shrink)
                    .style(style::Container::Invisible),
                )
                .direction(Direction::Both {
                    vertical: Scrollbar::default(),
                    horizontal: Scrollbar::default(),
                })
                .style(style::Scrollable::Description),
            )
            .width(Length::Fill)
            .style(style::Container::Frame),
        )
        .width(Length::Fill)
        .max_height(150)
        .padding([0, 10]);

        let multi_user = settings.device.multi_user_mode;
        let several_users = device.user_list.iter().filter(|&u| !u.protected).count() > 1;
        let mut body = column![title_ctn].spacing(10).align_x(Alignment::Center);
        if !multi_user || several_users {
            body = body.push(users_ctn);
        }
        if multi_user && several_users {
            body = body.push(row![explaination_ctn].padding([0, 10]));
        }
        body = body
            .push(container(recap_view).padding(10))
            .push(mode_row)
            .push(selected_pkgs_ctn)
            .push(modal_btn_row);

        container(body)
            .width(900)
            .height(Length::Shrink)
            .max_height(700)
            .style(style::Container::Background)
            .into()
    }

    /// Order the visible rows by purpose group, count each group, and drop the
    /// rows of folded groups.
    fn group_filtered_packages(&mut self) {
        let i_user = self.selected_user.unwrap_or_default().index;
        let Some(rows) = self.phone_packages.get(i_user) else {
            return;
        };
        // Stable: rows keep their list order inside a group.
        self.filtered_packages.sort_by_key(|&i| rows[i].category);
        self.group_counts.clear();
        for &i in &self.filtered_packages {
            match self.group_counts.last_mut() {
                Some((c, n)) if *c == rows[i].category => *n += 1,
                _ => self.group_counts.push((rows[i].category, 1)),
            }
        }
        let collapsed = &self.collapsed_groups;
        self.filtered_packages
            .retain(|&i| !collapsed.contains(&rows[i].category));
    }

    fn filter_package_lists(&mut self) {
        let list_filter: UadList = self.selected_list.expect("UAD-list type must be selected");
        let package_filter: PackageState = self
            .selected_package_state
            .expect("pack-state must be selected");
        let removal_filter: Removal = self
            .selected_removal
            .expect("removal recommendation must be selected");
        let user_apps_only = self.user_apps_only;

        self.filtered_packages = self.phone_packages
            [self.selected_user.expect("User must be selected").index]
            .iter()
            // we must filter the indices associated with pack-rows,
            // that's why `enumerate` is before `filter`.
            .enumerate()
            .filter(|(_, p)| {
                // In "user apps only" mode, drop system packages and ignore the
                // removal-tier filter (those tiers describe the curated debloat
                // lists, which don't apply to user-installed apps).
                (!user_apps_only || !p.is_system)
                    && (list_filter == UadList::All || p.list == list_filter)
                    && (package_filter == PackageState::All || p.state == package_filter)
                    && (user_apps_only
                        || removal_filter == Removal::All
                        || p.removal == removal_filter)
                    && (self.input_value.is_empty()
                        || matches_search(&p.name, &self.input_value, Some(&p.description))
                        || matches_search(p.category.label(), &self.input_value, None)
                        || matches_search(&p.friendly_name, &self.input_value, None))
            })
            .map(|(i, _)| i)
            .collect();
        if self.group_by_purpose {
            self.group_filtered_packages();
        }
        // Never leave the panel (and Space) acting on a row that is not shown.
        if self.panel_open && !self.filtered_packages.contains(&self.current_package_index) {
            self.close_panel();
        }
    }

    fn load_packages(
        uad_list: &PackageHashMap,
        device_serial: &str,
        user_list: &[User],
    ) -> Vec<Vec<PackageRow>> {
        // Overlay any previously-cached AI enrichment (friendly names +
        // descriptions for otherwise-unknown packages). Purely from disk — no
        // network here, so load stays fast and works offline.
        let ai_cache = uad_core::ai::load_cache();
        // Mark third-party (user-installed) apps and overlay cached AI data.
        let finish = |mut rows: Vec<PackageRow>, uid: Option<u16>| -> Vec<PackageRow> {
            let third_party = uad_core::utils::list_third_party_packages(device_serial, uid);
            for row in &mut rows {
                row.is_system = !third_party.contains(&row.name);
                if let Some(info) = ai_cache.get(&row.name) {
                    row.apply_ai_category(&info.category);
                    if !info.friendly_name.is_empty() {
                        row.friendly_name = info.friendly_name.clone();
                    }
                    if !info.description.is_empty()
                        && (row.description.is_empty()
                            || row.description.starts_with("[No description]"))
                    {
                        row.description = info.description.clone();
                    }
                }
            }
            rows
        };
        if user_list.len() <= 1 {
            vec![finish(
                fetch_packages(uad_list, device_serial, None)
                    .into_iter()
                    .map(PackageRow::from)
                    .collect(),
                None,
            )]
        } else {
            user_list
                .iter()
                .map(|user| {
                    finish(
                        fetch_packages(uad_list, device_serial, Some(user.id))
                            .into_iter()
                            .map(PackageRow::from)
                            .collect(),
                        Some(user.id),
                    )
                })
                .collect()
        }
    }

    fn init_apps_view(remote: bool, phone: &Phone) -> (PackageHashMap, UadListState) {
        let uad_lists = load_debloat_lists(remote);
        match uad_lists {
            Ok(list) => {
                if phone.adb_id.is_empty() {
                    warn!("AppsView ready but no phone found");
                }
                (list, UadListState::Done)
            }
            Err(local_list) => {
                error!(
                    "Error loading remote debloat list for the phone. Fallback to embedded (and outdated) list"
                );
                (local_list, UadListState::Failed)
            }
        }
    }

    // === Split handlers to keep update short ===
    fn on_modal_hide(&mut self) -> Task<Message> {
        self.selection_modal = false;
        self.error_modal = None;
        self.export_modal = false;
        Task::none()
    }

    fn on_modal_validate(
        &mut self,
        settings: &Settings,
        selected_device: &mut Phone,
    ) -> Task<Message> {
        self.fallback_notifications.clear();
        let mut commands = vec![];
        self.selected_packages.sort_unstable();
        self.selected_packages.dedup();
        for selection in &self.selected_packages {
            commands.append(&mut build_action_pkg_commands(
                &self.phone_packages,
                selected_device,
                &settings.device,
                *selection,
            ));
        }
        self.selection_modal = false;
        Task::batch(commands)
    }

    fn on_restoring_device(&mut self, output: Result<PackageInfo, AdbError>) -> Task<Message> {
        let i_user = self.selected_user.unwrap_or_default().index;
        if let Ok(p) = output {
            self.loading_state =
                LoadingState::RestoringDevice(self.phone_packages[i_user][p.index].name.clone());
        } else {
            self.loading_state = LoadingState::RestoringDevice("Error [TODO]".to_string());
        }
        Task::none()
    }

    fn on_load_uad_list(&mut self, remote: bool, selected_device: &Phone) -> Task<Message> {
        info!("{:-^65}", "-");
        info!(
            "ANDROID_SDK: {} | DEVICE: {}",
            selected_device.android_sdk, selected_device.model
        );
        info!("{:-^65}", "-");
        self.loading_state = LoadingState::DownloadingList;
        let phone = selected_device.clone();
        Task::perform(
            async move { Self::init_apps_view(remote, &phone) },
            Message::LoadPhonePackages,
        )
    }

    fn on_load_phone_packages(
        &mut self,
        payload: (PackageHashMap, UadListState),
        selected_device: &Phone,
        list_update_state: &mut UadListState,
    ) -> Task<Message> {
        let (uad_list, list_state) = payload;
        self.loading_state = LoadingState::LoadingPackages;
        self.uad_lists.clone_from(&uad_list);
        *list_update_state = list_state;
        let device_serial = selected_device.adb_id.clone();
        let user_list = selected_device.user_list.clone();
        Task::perform(
            async move { Self::load_packages(&uad_list, &device_serial, &user_list) },
            Message::ApplyFilters,
        )
    }

    fn on_apply_filters(&mut self, packages: Vec<Vec<PackageRow>>) -> Task<Message> {
        let i_user = self.selected_user.unwrap_or_default().index;
        // Indexes into the old package list mean nothing in the new one.
        self.panel_open = false;
        self.chat_mode = false;
        self.current_package_index = 0;
        self.selection_anchor = None;
        self.shift_held = false;
        self.phone_packages = packages;
        self.filtered_packages = (0..self.phone_packages[i_user].len()).collect();
        // Reopen on the view the user left last time (defaults match the
        // previously hard-coded all lists / enabled / recommended).
        let filters = Config::filters();
        self.selected_removal = Some(filters.removal);
        self.selected_package_state = Some(filters.state);
        self.selected_list = Some(filters.list);
        self.user_apps_only = filters.user_apps_only;
        self.group_by_purpose = filters.group_by_purpose;
        self.selected_user = Some(User::default());
        self.fallback_notifications.clear();
        Self::filter_package_lists(self);
        self.loading_state = LoadingState::Ready;
        // Start naming what the user is about to look at.
        self.maybe_auto_enrich()
    }

    fn on_toggle_all_selected(
        &mut self,
        selected: bool,
        settings: &Settings,
        selected_device: &Phone,
    ) -> Task<Message> {
        let i_user = self.selected_user.unwrap_or_default().index;
        for i in self.filtered_packages.clone() {
            if self.phone_packages[i_user][i].selected != selected {
                self.set_selected(i, selected, settings, selected_device);
            }
        }
        self.all_selected = selected;
        Task::none()
    }

    fn on_search_input_changed(&mut self, letter: String) -> Task<Message> {
        self.input_value = letter;
        Self::filter_package_lists(self);
        Task::none()
    }

    fn on_list_selected(&mut self, list: UadList) -> Task<Message> {
        self.selected_list = Some(list);
        self.apply_filter_change()
    }

    fn on_package_state_selected(&mut self, package_state: PackageState) -> Task<Message> {
        self.selected_package_state = Some(package_state);
        self.apply_filter_change()
    }

    fn on_removal_selected(&mut self, removal: Removal) -> Task<Message> {
        self.selected_removal = Some(removal);
        self.apply_filter_change()
    }

    /// True when the list is showing anything less than every package of the
    /// selected user.
    fn has_active_filters(&self) -> bool {
        self.selected_list.unwrap_or_default() != UadList::All
            || self.selected_package_state.unwrap_or_default() != PackageState::All
            || self.selected_removal.unwrap_or_default() != Removal::All
            || self.user_apps_only
            || !self.input_value.is_empty()
    }

    /// Show everything: every list, state and removal tier, system apps
    /// included, search cleared.
    fn on_clear_filters(&mut self) -> Task<Message> {
        self.selected_list = Some(UadList::All);
        self.selected_package_state = Some(PackageState::All);
        self.selected_removal = Some(Removal::All);
        self.user_apps_only = false;
        self.input_value.clear();
        self.apply_filter_change()
    }

    /// Re-filter after a filter widget changed, remember the new selection for
    /// the next launch, and name whatever just came into view.
    fn apply_filter_change(&mut self) -> Task<Message> {
        Self::filter_package_lists(self);
        // Changing the view is also the natural moment to retry naming: a batch
        // that failed wholesale (proxy down) parked the automatic chain, and
        // ids already tried stay skipped, so this only reaches new packages.
        self.ai_auto_disabled = false;
        Config::save_filters(&FilterSettings {
            list: self.selected_list.unwrap_or_default(),
            state: self.selected_package_state.unwrap_or_default(),
            removal: self.selected_removal.unwrap_or_default(),
            user_apps_only: self.user_apps_only,
            group_by_purpose: self.group_by_purpose,
        });
        self.maybe_auto_enrich()
    }

    #[allow(clippy::too_many_lines, reason = "One arm per row message")]
    fn on_list_row(
        &mut self,
        i_package: usize,
        row_message: &RowMessage,
        settings: &Settings,
        selected_device: &mut Phone,
    ) -> Task<Message> {
        let i_user = self.selected_user.unwrap_or_default().index;
        #[expect(unused_must_use, reason = "side-effect")]
        {
            self.phone_packages[i_user][i_package]
                .update(row_message)
                .map(move |row_message| Message::List(i_package, row_message));
        }

        // Detect a double-click on a package row (two presses on the same row
        // within 500ms) to open the AI chat panel.
        let mut open_chat = false;
        if matches!(*row_message, RowMessage::PackagePressed) {
            let now = std::time::Instant::now();
            open_chat = self.last_package_click.is_some_and(|(idx, t)| {
                idx == i_package && now.duration_since(t) < std::time::Duration::from_millis(500)
            });
            self.last_package_click = Some((i_package, now));
        }

        let package = &mut self.phone_packages[i_user][i_package];

        match *row_message {
            RowMessage::ToggleSelection(toggle) => {
                let targets = if self.shift_held {
                    self.range_to(i_package)
                } else {
                    vec![i_package]
                };
                self.selection_anchor = Some(i_package);
                for i in targets {
                    self.set_selected(i, toggle, settings, selected_device);
                }
                Task::none()
            }
            RowMessage::ToggleState => {
                self.fallback_notifications.clear();
                Task::batch(build_state_toggle_commands(
                    &self.phone_packages,
                    selected_device,
                    &settings.device,
                    (i_user, i_package),
                ))
            }
            RowMessage::PackagePressed => {
                self.description = package.clone().description;
                self.description_content = text_editor::Content::with_text(&package.description);
                package.current = true;
                if self.current_package_index != i_package
                    && let Some(prev) =
                        self.phone_packages[i_user].get_mut(self.current_package_index)
                {
                    prev.current = false;
                }
                self.current_package_index = i_package;
                self.panel_open = true;
                // `package` borrow has ended (last use above). A double-click
                // opens/refreshes the AI chat for this package; a single click
                // returns the panel to the description view.
                if open_chat {
                    self.on_open_chat()
                } else {
                    self.chat_mode = false;
                    Task::none()
                }
            }
        }
    }

    /// Visible rows from the Shift+click anchor to `i_package`, inclusive.
    /// Falls back to just `i_package` when the anchor is not visible.
    fn range_to(&self, i_package: usize) -> Vec<usize> {
        let anchor = self.selection_anchor.unwrap_or(i_package);
        let pos_of = |i: usize| self.filtered_packages.iter().position(|&x| x == i);
        match (pos_of(anchor), pos_of(i_package)) {
            (Some(a), Some(b)) => self.filtered_packages[a.min(b)..=a.max(b)].to_vec(),
            _ => vec![i_package],
        }
    }

    /// Select or unselect one package (for every unprotected user in
    /// multi-user mode). Unsafe packages stay unselected unless expert mode is on.
    fn set_selected(
        &mut self,
        i_package: usize,
        toggle: bool,
        settings: &Settings,
        selected_device: &Phone,
    ) {
        let i_user = self.selected_user.unwrap_or_default().index;
        let Some(package) = self
            .phone_packages
            .get_mut(i_user)
            .and_then(|pkgs| pkgs.get_mut(i_package))
        else {
            return;
        };
        if package.removal == Removal::Unsafe && !settings.general.expert_mode {
            package.selected = false;
            return;
        }

        if settings.device.multi_user_mode {
            for u in selected_device.user_list.iter().filter(|&u| !u.protected) {
                if let Some(pkg) = self
                    .phone_packages
                    .get_mut(u.index)
                    .and_then(|pkgs| pkgs.get_mut(i_package))
                {
                    pkg.selected = toggle;
                    if toggle && !self.selected_packages.contains(&(u.index, i_package)) {
                        self.selected_packages.push((u.index, i_package));
                    }
                }
            }
            if !toggle {
                self.selected_packages.retain(|&x| x.1 != i_package);
            }
        } else {
            package.selected = toggle;
            if toggle {
                if !self.selected_packages.contains(&(i_user, i_package)) {
                    self.selected_packages.push((i_user, i_package));
                }
            } else {
                self.selected_packages
                    .retain(|&x| x.1 != i_package || x.0 != i_user);
            }
        }
    }

    fn on_apply_action_on_selection(&mut self) -> Task<Message> {
        self.selection_modal = true;
        Task::none()
    }

    fn on_user_selected(&mut self, user: User) -> Task<Message> {
        self.close_panel();
        self.selection_anchor = None;
        self.selected_user = Some(user);
        self.fallback_notifications.clear();
        self.filtered_packages = (0..self.phone_packages[user.index].len()).collect();
        Self::filter_package_lists(self);
        self.maybe_auto_enrich()
    }

    #[allow(
        clippy::too_many_lines,
        reason = "Complex verification and fallback logic"
    )]
    //this functions matches the adb command to two types, when it is a soft issue and when it is a hard issue
    // soft issue: utilizes core::sync::attempt_fallback in the case the state that wanted to be changed wasn't in fact changed
    // hard issue: does basically nothing in most cases FIXME, besides handling enabling packages.
    // also this really should be refactored, these are gigantic code blocks
    fn on_verify_and_fallback(
        &mut self,
        res: Result<PackageInfo, AdbError>,
        selected_device: &Phone,
    ) -> Task<Message> {
        match res {
            Ok(p) => {
                // Snapshot minimal info to move into background task
                let i_user = p.i_user;
                let index = p.index;
                let pkg_name = self.phone_packages[i_user][index].name.clone();
                let current_state = self.phone_packages[i_user][index].state;
                // What the queueing flow actually asked for — re-deriving it
                // here would mis-verify the row toggle, whose target ignores
                // `disable_mode`.
                let wanted_state = p.wanted_state;
                let before_cross_user_states = p.before_cross_user_states.clone();
                let note = p.note.clone();
                let device = selected_device.clone();
                let user_id = device.user_list[i_user].id;

                // Offload verification + potential fallback to background
                Task::perform(
                    async move {
                        // Blocking ADB calls happen here (off UI thread)
                        let actual_state_opt = uad_core::sync::verify_package_state(
                            &pkg_name,
                            device.adb_id.as_str(),
                            Some(user_id),
                        );

                        match actual_state_opt {
                            Some(actual_state) if actual_state == wanted_state => {
                                // Check cross-user behavior
                                let error_modal = uad_core::sync::detect_cross_user_behavior(
                                    &pkg_name,
                                    device.adb_id.as_str(),
                                    user_id,
                                    wanted_state,
                                    actual_state,
                                    &device,
                                    &before_cross_user_states,
                                )
                                .map(|notification| {
                                    format!(
                                        "Cross-User Behavior Detected:\n\n{notification}\n\n\
                                        This is unusual behavior that may be specific to your device manufacturer (OEM). \
                                        The package state has been successfully changed on the target user."
                                    )
                                });

                                VerifyAndFallbackResult {
                                    i_user,
                                    index,
                                    new_state: wanted_state,
                                    notification: note,
                                    error_modal,
                                }
                            }
                            // A package that has completely vanished from the device
                            // (verify -> None) has effectively reached the Uninstalled
                            // state: third-party apps removed with `--user 0` disappear
                            // from `pm list packages` entirely. Treat absence as a
                            // successful uninstall instead of a failed verification.
                            None if wanted_state == PackageState::Uninstalled => {
                                VerifyAndFallbackResult {
                                    i_user,
                                    index,
                                    new_state: PackageState::Uninstalled,
                                    notification: None,
                                    error_modal: None,
                                }
                            }
                            actual_state_opt => {
                                // Package doesn't exist (None) or has wrong state - try fallback
                                let actual_state =
                                    actual_state_opt.unwrap_or(PackageState::Uninstalled);
                                // Create CorePackage for fallback
                                let core_package = uad_core::sync::CorePackage {
                                    name: pkg_name.clone(),
                                    description: String::new(),
                                    removal: Removal::All,
                                    state: current_state,
                                    list: UadList::Unlisted,
                                };
                                let fallback_result = uad_core::sync::attempt_fallback(
                                    &core_package,
                                    wanted_state,
                                    actual_state,
                                    device.user_list[i_user],
                                    &device,
                                );

                                let state_description = match actual_state_opt {
                                    Some(PackageState::Uninstalled) => "remains uninstalled",
                                    Some(PackageState::Disabled) => "was disabled",
                                    Some(PackageState::Enabled) => "was enabled",
                                    Some(PackageState::All) => {
                                        "unexpected state (error determining state)"
                                    }
                                    None => "does not exist on device",
                                };

                                let (notification, new_state) = match fallback_result {
                                    Ok(fallback_action) => (
                                        Some(format!(
                                            "Package '{pkg_name}' was {} but {} instead. Fallback: {fallback_action}",
                                            match wanted_state {
                                                PackageState::Uninstalled => "uninstalled",
                                                PackageState::Disabled => "disabled",
                                                PackageState::Enabled => "enabled",
                                                PackageState::All => "modified",
                                            },
                                            state_description
                                        )),
                                        actual_state,
                                    ),
                                    Err(err) => (
                                        Some(format!(
                                            "Package '{pkg_name}' verification failed: {err}"
                                        )),
                                        current_state, // no change if fallback failed
                                    ),
                                };

                                VerifyAndFallbackResult {
                                    i_user,
                                    index,
                                    new_state,
                                    notification,
                                    error_modal: None,
                                }
                            }
                        }
                    },
                    Message::VerifyAndFallbackFinished,
                )
            }

            //this is an example of how errors should be done, this is hard to implement however.
            // Err(AdbError::SecurityException(err)) => {

            // }
            //FIXME: this has to be changed as soon as possible, generic errors are bad practice
            // keep in mind most solutions to hard errors like this are going to be hacky
            // and weird.
            Err(AdbError::Generic(err)) => {
                // this is such a hacky solution
                if err.contains("Shell cannot change component state") {
                    // look for the "pm enable --user " to get the command
                    if let Some(start_index) = err.find("pm enable --user ") {
                        // slice the string starting from the end of the prefix
                        let remainder = &err[start_index + "pm enable --user ".len()..];
                        // split by whitespace to get the arguments: [ID, PACKAGE, ...]
                        let parts: Vec<&str> = remainder.split_whitespace().collect();

                        if parts.len() >= 2 {
                            let user_id_str = parts[0];
                            let pkg_name_str = parts[1];

                            let found_user = selected_device
                                .user_list
                                .iter()
                                .enumerate()
                                .find(|(_, u)| u.id.to_string() == user_id_str);

                            if let Some((i_user, user_ref)) = found_user {
                                // find the package index
                                let found_pkg = self.phone_packages[i_user]
                                    .iter()
                                    .enumerate()
                                    .find(|(_, p)| p.name == pkg_name_str);

                                if let Some((index, _)) = found_pkg {
                                    let user = *user_ref;
                                    let device = selected_device.clone();
                                    let pkg_name = pkg_name_str.to_string();

                                    // fallback task
                                    return Task::perform(
                                        async move {
                                            let temp_pkg = uad_core::sync::CorePackage {
                                                name: pkg_name.clone(),
                                                description: String::new(),
                                                removal: Removal::All,
                                                state: PackageState::Disabled,
                                                list: UadList::Unlisted,
                                            };

                                            // get uninstall command
                                            let uninstall_cmds =
                                                uad_core::sync::apply_pkg_state_commands(
                                                    &temp_pkg,
                                                    PackageState::Uninstalled,
                                                    user,
                                                    &device,
                                                );

                                            if let Some(cmd) = uninstall_cmds.first() {
                                                let _ = uad_core::sync::run_adb_shell_action(
                                                    &device.adb_id,
                                                    cmd,
                                                );
                                            }

                                            // reinstall/enable
                                            let temp_pkg_uninstalled =
                                                uad_core::sync::CorePackage {
                                                    name: pkg_name.clone(),
                                                    description: String::new(),
                                                    removal: Removal::All,
                                                    state: PackageState::Uninstalled,
                                                    list: UadList::Unlisted,
                                                };

                                            let enable_cmds =
                                                uad_core::sync::apply_pkg_state_commands(
                                                    &temp_pkg_uninstalled,
                                                    PackageState::Enabled,
                                                    user,
                                                    &device,
                                                );

                                            // lets enable the new package
                                            if let Some(cmd) = enable_cmds.first() {
                                                let _ = uad_core::sync::run_adb_shell_action(
                                                    &device.adb_id,
                                                    cmd,
                                                );
                                            }

                                            //verifies the final state for thread confirmation
                                            let actual_state =
                                                uad_core::sync::verify_package_state(
                                                    &pkg_name,
                                                    &device.adb_id,
                                                    Some(user.id),
                                                )
                                                .unwrap_or(PackageState::Uninstalled);
                                            VerifyAndFallbackResult {
                                                i_user,
                                                index,
                                                new_state: actual_state,
                                                notification: Some(format!(
                                                    "Attempted recovery for {pkg_name}"
                                                )),
                                                error_modal: None,
                                            }
                                        },
                                        Message::VerifyAndFallbackFinished,
                                    );
                                }
                            }
                        }
                    }
                }

                // Fallthrough: default error handling if parsing failed or unrelated error
                self.error_modal = Some(err);
                Task::none()
            }
        }
    }

    fn on_modal_user_selected(
        &mut self,
        user: User,
        settings: &mut Settings,
        selected_device: &mut Phone,
        list_update_state: &mut UadListState,
    ) -> Task<Message> {
        self.selected_user = Some(user);
        self.update(
            settings,
            selected_device,
            list_update_state,
            Message::UserSelected(user),
        )
    }

    fn on_clear_selected_packages(&mut self) -> Task<Message> {
        self.selected_packages = Vec::new();
        Task::none()
    }

    fn on_adb_satisfied(&mut self, result: bool) -> Task<Message> {
        self.is_adb_satisfied = result;
        Task::none()
    }

    fn on_update_failed(&mut self) -> Task<Message> {
        self.loading_state = LoadingState::FailedToUpdate;
        Task::none()
    }

    fn on_go_to_url(url: PathBuf) -> Task<Message> {
        open_url(url);
        Task::none()
    }

    fn on_export_selection(&mut self) -> Task<Message> {
        let i_user = self.selected_user.unwrap_or_default().index;
        let package_names: Vec<String> = self.phone_packages[i_user]
            .iter()
            .filter(|p| p.selected)
            .map(|p| p.name.clone())
            .collect();
        Task::perform(
            async move { export_selection(&package_names) },
            Message::SelectionExported,
        )
    }

    fn on_selection_exported(&mut self, export: Result<bool, String>) -> Task<Message> {
        match export {
            Ok(_) => self.export_modal = true,
            Err(err) => error!("Failed to export current selection: {err:?}"),
        }
        Task::none()
    }

    fn on_description_edit(&mut self, action: text_editor::Action) -> Task<Message> {
        match action {
            text_editor::Action::Scroll { lines: _ } | text_editor::Action::Edit(_) => {}
            _ => {
                self.description_content.perform(action);
            }
        }
        Task::none()
    }

    fn on_copy_error(&mut self, err: String) -> Task<Message> {
        self.copy_confirmation = true;
        Task::batch(vec![
            iced::clipboard::write::<Message>(err),
            Task::perform(
                // intentional delay
                async { std::thread::sleep(std::time::Duration::from_secs(1)) },
                |()| Message::HideCopyConfirmation,
            ),
        ])
    }

    fn on_hide_copy_confirmation(&mut self) -> Task<Message> {
        self.copy_confirmation = false;
        Task::none()
    }
}

impl List {
    fn on_dismiss_fallback_notifications(&mut self) -> Task<Message> {
        self.fallback_notifications.clear();
        Task::none()
    }
}
fn error_view<'a>(
    error: &'a str,
    content: Column<'a, Message, Theme, Renderer>,
    copy_confirmation: bool,
) -> Modal<'a, Message, Theme, Renderer> {
    let title_ctn = container(
        row![text("Failed to perform ADB operation").size(24)].align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .style(style::Container::Frame)
    .padding([10, 0])
    .center_y(Length::Shrink)
    .center_x(Length::Shrink);

    let modal_btn_row = row![
        button(
            text(if copy_confirmation {
                "Copied!"
            } else {
                "Copy error"
            })
            .width(Length::Fill)
            .align_x(alignment::Horizontal::Center),
        )
        .width(Length::Fill)
        .on_press_maybe(if copy_confirmation {
            None
        } else {
            Some(Message::CopyError(error.to_string()))
        })
        .style(style::Button::Primary),
        button(
            text("Close")
                .width(Length::Fill)
                .align_x(alignment::Horizontal::Center),
        )
        .width(Length::Fill)
        .on_press(Message::ModalHide)
    ]
    .padding(iced::Padding {
        top: 10.0,
        right: 0.0,
        bottom: 0.0,
        left: 0.0,
    });

    let text_box = scrollable(text(error).width(Length::Fill)).height(400);

    let ctn = container(column![title_ctn, text_box, modal_btn_row])
        .height(Length::Shrink)
        .max_height(700)
        .padding(10)
        .style(style::Container::Frame);

    Modal::new(content, ctn).on_blur(Message::ModalHide)
}

fn waiting_view<'a>(
    displayed_text: &(impl ToString + ?Sized),
    btn: Option<button::Button<'a, Message, Theme, Renderer>>,
    text_style: impl Fn(&Theme) -> iced::widget::text::Style + 'a,
) -> Element<'a, Message, Theme, Renderer> {
    let col = column![]
        .spacing(10)
        .align_x(Alignment::Center)
        .push(text(displayed_text.to_string()).style(text_style).size(20));

    let col = match btn {
        Some(btn) => col.push(btn.style(style::Button::Primary).padding([5, 10])),
        None => col,
    };

    container(col)
        .width(Length::Fill)
        .height(Length::Fill)
        .center_y(Length::Fill)
        .center_x(Length::Fill)
        .style(style::Container::Frame)
        .into()
}

fn build_action_pkg_commands(
    packages: &[Vec<PackageRow>],
    device: &Phone,
    settings: &DeviceSettings,
    selection: (usize, usize),
) -> Vec<Task<Message>> {
    let pkg = &packages[selection.0][selection.1];
    let wanted_state = pkg.state.opposite(settings.disable_mode);

    let mut commands = vec![];
    for u in device.user_list.iter().filter(|&&u| {
        !u.protected
            && packages
                .get(u.index)
                .and_then(|user_pkgs| user_pkgs.get(selection.1))
                .is_some_and(|row_pkg| {
                    // Only apply to users where package is explicitly selected
                    // OR if multi_user_mode is enabled AND this is the initiating user
                    row_pkg.selected || (settings.multi_user_mode && u.index == selection.0)
                })
    }) {
        let u_pkg = &packages[u.index][selection.1];
        let wanted_state = if settings.multi_user_mode {
            wanted_state
        } else {
            u_pkg.state.opposite(settings.disable_mode)
        };

        commands.append(&mut queue_state_change(
            apply_pkg_state_commands(&u_pkg.into(), wanted_state, *u, device),
            &u_pkg.name,
            wanted_state,
            *u,
            device,
            (selection.1, pkg.removal.to_string()),
        ));
    }
    commands
}

/// Commands for the per-row state toggle.
///
/// Unlike apply-selection this never uninstalls and never consults
/// `disable_mode`: it flips one package between `Enabled` and `Disabled` on the
/// user being viewed, or on every unprotected user in multi-user mode.
fn build_state_toggle_commands(
    packages: &[Vec<PackageRow>],
    device: &Phone,
    settings: &DeviceSettings,
    selection: (usize, usize),
) -> Vec<Task<Message>> {
    let (i_user, i_pkg) = selection;
    let pkg = &packages[i_user][i_pkg];
    let wanted_state = match pkg.state {
        PackageState::Enabled => PackageState::Disabled,
        PackageState::Disabled => PackageState::Enabled,
        // Uninstalled packages have nothing to toggle — the view doesn't offer
        // it, and restoring stays part of the select-and-apply flow.
        PackageState::Uninstalled | PackageState::All => return vec![],
    };

    // A device that reported no users at all still has an implicit user 0.
    let users: Vec<User> = if device.user_list.is_empty() {
        vec![User::default()]
    } else if settings.multi_user_mode {
        device
            .user_list
            .iter()
            .copied()
            .filter(|u| !u.protected)
            .collect()
    } else {
        device
            .user_list
            .iter()
            .copied()
            .filter(|u| u.index == i_user)
            .collect()
    };

    users
        .into_iter()
        .flat_map(|u| {
            let u_pkg = packages
                .get(u.index)
                .and_then(|p| p.get(i_pkg))
                .unwrap_or(pkg);
            queue_state_change(
                state_toggle_actions(&u_pkg.name, wanted_state, u, device),
                &u_pkg.name,
                wanted_state,
                u,
                device,
                (i_pkg, pkg.removal.to_string()),
            )
        })
        .collect()
}

/// Commands behind the row toggle.
///
/// Deliberately *not* [`apply_pkg_state_commands`]: UAD's normal disable also
/// runs `pm clear`, wiping the app's data. A one-click toggle has to be
/// reversible, so this only force-stops and disables, leaving logins and
/// settings intact.
fn state_toggle_actions(
    pkg_name: &str,
    wanted_state: PackageState,
    user: User,
    device: &Phone,
) -> Vec<String> {
    let commands: &[&str] = match wanted_state {
        // `pm disable-user` only exists from Android 6 (SDK 23).
        PackageState::Disabled if device.android_sdk >= 23 => &["pm disable-user", "am force-stop"],
        PackageState::Enabled => &["pm enable"],
        _ => &[],
    };
    request_builder(
        commands,
        pkg_name,
        supports_multi_user(device).then_some(user),
    )
}

/// Turn ADB actions into tasks. Only the first reports back for verification —
/// several commands still add up to a single state change.
fn queue_state_change(
    actions: Vec<String>,
    pkg_name: &str,
    wanted_state: PackageState,
    user: User,
    device: &Phone,
    (index, removal): (usize, String),
) -> Vec<Task<Message>> {
    actions
        .into_iter()
        .enumerate()
        .map(|(j, action)| {
            let p_info = PackageInfo {
                i_user: user.index,
                index,
                removal: removal.clone(),
                // Will be filled asynchronously before running the adb action
                before_cross_user_states: vec![],
                wanted_state,
                note: None,
            };
            // Clone data before async block to avoid borrowing issues
            let device_serial = device.adb_id.clone();
            let package_name = pkg_name.to_string();
            let user_id = user.id;
            let phone = device.clone();
            Task::perform(
                async move {
                    run_adb_action_with_before_states(
                        &device_serial,
                        &action,
                        p_info,
                        &package_name,
                        user_id,
                        &phone,
                    )
                },
                if j == 0 {
                    Message::VerifyAndFallback
                } else {
                    |_| Message::Nothing
                },
            )
        })
        .collect()
}

fn run_adb_action_with_before_states(
    device_serial: &str,
    action: &str,
    mut p_info: PackageInfo,
    package_name: &str,
    target_user_id: u16,
    phone: &Phone,
) -> Result<PackageInfo, AdbError> {
    // Capture before-state in background to avoid blocking UI thread
    let before_states = uad_core::sync::capture_cross_user_states(
        package_name,
        device_serial,
        target_user_id,
        phone,
    );
    p_info.before_cross_user_states = before_states;
    // Run the ADB action
    match uad_core::sync::run_adb_shell_action(device_serial, action) {
        Ok(_) => Ok(p_info),
        Err(AdbError::Generic(err))
            if p_info.wanted_state == PackageState::Uninstalled
                && uad_core::sync::is_uninstall_refused(&err) =>
        {
            disable_instead(device_serial, p_info, package_name, target_user_id, phone)
                .ok_or(AdbError::Generic(err))
        }
        Err(e) => Err(e),
    }
}

/// Some Android versions (e.g. 17) refuse `pm uninstall --user` on system
/// apps without root. The user asked for the app to be gone, so disable it
/// instead and say so, rather than failing with a raw adb error.
/// Returns `None` when disabling isn't possible either.
fn disable_instead(
    device_serial: &str,
    mut p_info: PackageInfo,
    package_name: &str,
    target_user_id: u16,
    phone: &Phone,
) -> Option<PackageInfo> {
    let user = *phone.user_list.iter().find(|u| u.id == target_user_id)?;
    let pkg = uad_core::sync::CorePackage {
        name: package_name.to_string(),
        description: String::new(),
        removal: Removal::All,
        state: PackageState::Enabled,
        list: UadList::Unlisted,
    };
    let commands = apply_pkg_state_commands(&pkg, PackageState::Disabled, user, phone);
    // The first command changes the state; the rest (force-stop, clear) are
    // best-effort, as in the normal disable flow.
    let (first, rest) = commands.split_first()?;
    uad_core::sync::run_adb_shell_action(device_serial, first).ok()?;
    for cmd in rest {
        let _ = uad_core::sync::run_adb_shell_action(device_serial, cmd);
    }
    info!("{package_name}: uninstall refused by the device, disabled instead");
    p_info.wanted_state = PackageState::Disabled;
    p_info.note = Some(format!(
        "'{package_name}': this phone only lets root uninstall system apps, so it was disabled instead."
    ));
    Some(p_info)
}

fn recap<'a>(settings: &Settings, recap: &SummaryEntry) -> Element<'a, Message, Theme, Renderer> {
    container(
        row![
            text(recap.category.to_string())
                .size(19)
                .width(Length::FillPortion(1)),
            rule::vertical(5),
            row![
                if settings.device.disable_mode {
                    text("Disable").style(style::Text::Danger)
                } else {
                    text("Uninstall").style(style::Text::Danger)
                },
                Space::new().width(Length::Fill),
                text(recap.discard.to_string()).style(style::Text::Danger)
            ]
            .width(Length::FillPortion(1)),
            rule::vertical(5),
            row![
                if settings.device.disable_mode {
                    text("Enable").style(style::Text::Ok)
                } else {
                    text("Restore").style(style::Text::Ok)
                },
                Space::new().width(Length::Fill),
                text(recap.restore.to_string()).style(style::Text::Ok)
            ]
            .width(Length::FillPortion(1))
        ]
        .spacing(20)
        .padding(iced::Padding {
            top: 0.0,
            right: 10.0,
            bottom: 0.0,
            left: 0.0,
        })
        .width(Length::Fill)
        .align_y(Alignment::Center),
    )
    .padding(10)
    .width(Length::Fill)
    .height(45)
    .style(style::Container::Frame)
    .into()
}
