//! Backup/Restore tab: reinstall apps from the backup folder set in Settings.
//! (The backup action itself comes later.)

use crate::helpers::button_primary;
use crate::theme::Theme;
use crate::{style, widgets::text};
use iced::widget::{
    Space, button, checkbox, column, container, pick_list, row, scrollable, text_input,
};
use iced::{Alignment, Element, Length, Renderer, Task};
use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::path::{Path, PathBuf};
use uad_core::adb::ACommand;
use uad_core::backup_restore::{BackupApp, InstallOutcome, install_app, scan_backup};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PhoneFilter {
    #[default]
    All,
    OnPhone,
    NotOnPhone,
}

impl PhoneFilter {
    pub const ALL: [Self; 3] = [Self::All, Self::OnPhone, Self::NotOnPhone];
}

impl fmt::Display for PhoneFilter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::All => "All apps",
            Self::OnPhone => "On phone",
            Self::NotOnPhone => "Not on phone",
        })
    }
}

const ALL_SOURCES: &str = "All sources";

#[derive(Debug, Clone)]
enum RowStatus {
    Idle,
    Queued,
    Installing,
    Done(InstallOutcome),
    Failed(String),
}

#[derive(Debug, Clone)]
struct AppRow {
    app: BackupApp,
    selected: bool,
    status: RowStatus,
}

#[derive(Debug)]
pub struct Backup {
    rows: Vec<AppRow>,
    error: Option<String>,
    scanned_folder: PathBuf,
    on_phone: HashSet<String>,
    phone_error: Option<String>,
    phone_filter: PhoneFilter,
    source: String,
    search: String,
    /// Collapsed category groups
    collapsed: HashSet<String>,
    queue: VecDeque<usize>,
    install_serial: String,
    batch_total: usize,
    batch_done: usize,
}

impl Default for Backup {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            error: None,
            scanned_folder: PathBuf::new(),
            on_phone: HashSet::new(),
            phone_error: None,
            phone_filter: PhoneFilter::default(),
            source: ALL_SOURCES.to_string(),
            search: String::new(),
            collapsed: HashSet::new(),
            queue: VecDeque::new(),
            install_serial: String::new(),
            batch_total: 0,
            batch_done: 0,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    /// (Re)scan the backup folder and the phone's package list
    Load,
    Scanned(Result<Vec<BackupApp>, String>),
    PhoneListed(Result<Vec<String>, String>),
    Toggle(usize),
    ToggleGroup(String),
    PhoneFilterChanged(PhoneFilter),
    SourceChanged(String),
    SearchChanged(String),
    SelectShown,
    ClearSelection,
    Install,
    Installed(usize, Result<InstallOutcome, String>),
}

fn list_phone_packages(serial: &str) -> Result<Vec<String>, String> {
    let mut all = ACommand::new()
        .shell(serial)
        .pm()
        .list_packages_sys(None, Some(0))?;
    all.extend(
        ACommand::new()
            .shell(serial)
            .pm()
            .list_packages_3rd(None, Some(0))?,
    );
    Ok(all)
}

#[allow(clippy::cast_precision_loss, reason = "display only")]
fn mb(bytes: u64) -> String {
    format!("{:.0} MB", bytes as f64 / 1_048_576.0)
}

impl Backup {
    fn is_installing(&self) -> bool {
        self.batch_done < self.batch_total
    }

    fn visible(&self) -> Vec<usize> {
        let q = self.search.to_lowercase();
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                let on = self.on_phone.contains(&r.app.package);
                (match self.phone_filter {
                    PhoneFilter::All => true,
                    PhoneFilter::OnPhone => on,
                    PhoneFilter::NotOnPhone => !on,
                }) && (self.source == ALL_SOURCES || r.app.source == self.source)
                    && (q.is_empty()
                        || r.app.label.to_lowercase().contains(&q)
                        || r.app.package.to_lowercase().contains(&q))
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Group is expanded (a search always shows every match)
    fn is_open(&self, category: &str) -> bool {
        !self.search.is_empty() || !self.collapsed.contains(category)
    }

    fn sources(&self) -> Vec<String> {
        let mut s: Vec<String> = self.rows.iter().map(|r| r.app.source.clone()).collect();
        s.sort();
        s.dedup();
        s.insert(0, ALL_SOURCES.to_string());
        s
    }

    fn refresh_phone(serial: &str) -> Task<Message> {
        let serial = serial.to_string();
        Task::perform(
            async move { list_phone_packages(&serial) },
            Message::PhoneListed,
        )
    }

    fn next_install(&mut self) -> Task<Message> {
        let Some(i) = self.queue.pop_front() else {
            return Self::refresh_phone(&self.install_serial);
        };
        self.rows[i].status = RowStatus::Installing;
        let app = self.rows[i].app.clone();
        let serial = self.install_serial.clone();
        Task::perform(async move { install_app(&serial, &app) }, move |r| {
            Message::Installed(i, r)
        })
    }

    #[allow(clippy::too_many_lines, reason = "flat message dispatch")]
    pub fn update(&mut self, msg: Message, folder: &Path, serial: &str) -> Task<Message> {
        match msg {
            Message::Load => {
                if self.is_installing() {
                    return Task::none();
                }
                let f = folder.to_path_buf();
                let scan = if self.rows.is_empty() || self.scanned_folder != f {
                    self.scanned_folder.clone_from(&f);
                    Task::perform(async move { scan_backup(&f) }, Message::Scanned)
                } else {
                    Task::none()
                };
                Task::batch([scan, Self::refresh_phone(serial)])
            }
            Message::Scanned(res) => {
                match res {
                    Ok(apps) => {
                        self.error = None;
                        // groups named "... skip ..." start collapsed
                        self.collapsed = apps
                            .iter()
                            .map(|a| a.category.clone())
                            .filter(|c| c.to_lowercase().contains("skip"))
                            .collect();
                        self.rows = apps
                            .into_iter()
                            .map(|app| AppRow {
                                app,
                                selected: false,
                                status: RowStatus::Idle,
                            })
                            .collect();
                    }
                    Err(e) => {
                        self.rows.clear();
                        self.error = Some(e);
                    }
                }
                self.source = ALL_SOURCES.to_string();
                Task::none()
            }
            Message::PhoneListed(res) => {
                match res {
                    Ok(pkgs) => {
                        self.phone_error = None;
                        self.on_phone = pkgs.into_iter().collect();
                    }
                    Err(e) => self.phone_error = Some(e),
                }
                Task::none()
            }
            Message::Toggle(i) => {
                if !self.is_installing()
                    && let Some(r) = self.rows.get_mut(i)
                {
                    r.selected = !r.selected;
                }
                Task::none()
            }
            Message::ToggleGroup(c) => {
                if !self.collapsed.remove(&c) {
                    self.collapsed.insert(c);
                }
                Task::none()
            }
            Message::PhoneFilterChanged(f) => {
                self.phone_filter = f;
                Task::none()
            }
            Message::SourceChanged(s) => {
                self.source = s;
                Task::none()
            }
            Message::SearchChanged(s) => {
                self.search = s;
                Task::none()
            }
            Message::SelectShown => {
                for i in self.visible() {
                    if self.is_open(&self.rows[i].app.category) {
                        self.rows[i].selected = true;
                    }
                }
                Task::none()
            }
            Message::ClearSelection => {
                for r in &mut self.rows {
                    r.selected = false;
                }
                Task::none()
            }
            Message::Install => {
                if self.is_installing() || serial.is_empty() {
                    return Task::none();
                }
                self.install_serial = serial.to_string();
                self.queue = self
                    .rows
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| r.selected)
                    .map(|(i, _)| i)
                    .collect();
                for &i in &self.queue {
                    self.rows[i].status = RowStatus::Queued;
                }
                self.batch_total = self.queue.len();
                self.batch_done = 0;
                self.next_install()
            }
            Message::Installed(i, res) => {
                self.batch_done += 1;
                let row = &mut self.rows[i];
                row.status = match res {
                    Ok(o) => {
                        row.selected = false;
                        self.on_phone.insert(row.app.package.clone());
                        RowStatus::Done(o)
                    }
                    Err(e) => RowStatus::Failed(e.lines().last().unwrap_or("failed").to_string()),
                };
                self.next_install()
            }
        }
    }

    #[allow(clippy::too_many_lines, reason = "single-screen layout")]
    pub fn view(&self, folder: &Path, has_device: bool) -> Element<'_, Message, Theme, Renderer> {
        let installing = self.is_installing();

        let header = row![
            text("Backup folder:"),
            text(folder.to_string_lossy().to_string()).style(style::Text::Commentary),
            Space::new().width(Length::Fill),
            text("(change it in Settings)")
                .size(13)
                .style(style::Text::Commentary),
            button_primary("Reload").on_press_maybe((!installing).then_some(Message::Load)),
        ]
        .spacing(10)
        .align_y(Alignment::Center);

        let filters = row![
            text_input("Search apps...", &self.search)
                .on_input(Message::SearchChanged)
                .padding(5),
            pick_list(
                PhoneFilter::ALL,
                Some(self.phone_filter),
                Message::PhoneFilterChanged
            ),
            pick_list(
                self.sources(),
                Some(self.source.clone()),
                Message::SourceChanged
            ),
        ]
        .spacing(10)
        .align_y(Alignment::Center);

        let visible = self.visible();
        let list: Element<'_, Message, Theme, Renderer> = if let Some(e) = &self.error {
            container(text(e.as_str()).style(style::Text::Danger))
                .padding(20)
                .into()
        } else {
            let mut col = column![].spacing(6);
            let mut last_cat: Option<&str> = None;
            for &i in &visible {
                let r = &self.rows[i];
                let cat = r.app.category.as_str();
                if last_cat != Some(cat) {
                    last_cat = Some(cat);
                    let in_group = visible
                        .iter()
                        .filter(|&&j| self.rows[j].app.category == cat);
                    let n = in_group.clone().count();
                    let n_sel = in_group.filter(|&&j| self.rows[j].selected).count();
                    let open = self.is_open(cat);
                    let label = if n_sel > 0 {
                        format!(
                            "{} {cat}   ({n} · {n_sel} selected)",
                            if open { "▾" } else { "▸" }
                        )
                    } else {
                        format!("{} {cat}   ({n})", if open { "▾" } else { "▸" })
                    };
                    col =
                        col.push(
                            button(text(label).size(18).style(|t: &Theme| {
                                iced::widget::text::Style {
                                    color: Some(t.palette().bright.primary),
                                }
                            }))
                            .padding([10, 4])
                            .width(Length::Fill)
                            .style(style::Button::Hidden)
                            .on_press(Message::ToggleGroup(cat.to_string())),
                        );
                }
                if !self.is_open(cat) {
                    continue;
                }
                let on = self.on_phone.contains(&r.app.package);
                let (status, st_style): (String, fn(&Theme) -> iced::widget::text::Style) =
                    match &r.status {
                        RowStatus::Idle if on => ("on phone".into(), style::Text::Commentary),
                        RowStatus::Idle => (String::new(), style::Text::Default),
                        RowStatus::Queued => ("waiting…".into(), style::Text::Commentary),
                        RowStatus::Installing => ("installing…".into(), style::Text::Default),
                        RowStatus::Done(InstallOutcome::Plain) if r.app.is_play() => {
                            ("✔ installed (no auto-update)".into(), style::Text::Ok)
                        }
                        RowStatus::Done(_) => ("✔ installed".into(), style::Text::Ok),
                        RowStatus::Failed(e) => (format!("✖ {e}"), style::Text::Danger),
                    };
                let content = row![
                    checkbox(r.selected)
                        .on_toggle_maybe((!installing).then_some(move |_| Message::Toggle(i)))
                        .size(20)
                        .style(style::CheckBox::PackageEnabled),
                    column![
                        text(r.app.label.as_str()),
                        text(r.app.package.as_str())
                            .size(12)
                            .style(style::Text::Commentary),
                    ]
                    .width(Length::FillPortion(4)),
                    text(r.app.source.as_str())
                        .size(14)
                        .width(Length::Fixed(80.0)),
                    text(mb(r.app.size_bytes))
                        .size(14)
                        .width(Length::Fixed(70.0)),
                    text(status)
                        .size(13)
                        .style(st_style)
                        .width(Length::FillPortion(3)),
                ]
                .spacing(10)
                .align_y(Alignment::Center);
                col = col.push(row![
                    button(content)
                        .padding(8)
                        .width(Length::Fill)
                        .style(if r.selected {
                            style::Button::SelectedPackage
                        } else {
                            style::Button::NormalPackage
                        })
                        .on_press_maybe((!installing).then_some(Message::Toggle(i))),
                    Space::new().width(Length::Fixed(15.0)),
                ]);
            }
            scrollable(col)
                .height(Length::Fill)
                .style(style::Scrollable::Packages)
                .into()
        };

        let n_sel = self.rows.iter().filter(|r| r.selected).count();
        let sel_bytes: u64 = self
            .rows
            .iter()
            .filter(|r| r.selected)
            .map(|r| r.app.size_bytes)
            .sum();
        let status_text = if installing {
            format!(
                "Installing {} of {}…",
                (self.batch_done + 1).min(self.batch_total),
                self.batch_total
            )
        } else if let Some(e) = &self.phone_error {
            format!("Can't read phone apps: {e}")
        } else if !has_device {
            "No device connected".to_string()
        } else {
            format!(
                "{} apps in backup · {} shown · {n_sel} selected ({})",
                self.rows.len(),
                visible.len(),
                mb(sel_bytes)
            )
        };

        let can_install = !installing && has_device && n_sel > 0;
        let footer = row![
            text(status_text),
            Space::new().width(Length::Fill),
            button_primary("Select shown")
                .on_press_maybe((!installing).then_some(Message::SelectShown)),
            button_primary("Clear")
                .on_press_maybe((!installing && n_sel > 0).then_some(Message::ClearSelection)),
            button_primary(text(format!("Install ({n_sel})")))
                .on_press_maybe(can_install.then_some(Message::Install)),
        ]
        .spacing(10)
        .align_y(Alignment::Center);

        container(
            column![header, filters, list, footer]
                .spacing(10)
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .padding(10)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }
}
