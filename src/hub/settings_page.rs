//! The settings page and the pi setup it shows.

use std::sync::atomic::{AtomicU64, Ordering};

use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};

use super::*;

/// Distinguishes Test connection runs across reopened settings pages, so a
/// cancelled run cannot overwrite the state of a newer one.
static NEXT_ACP_TEST: AtomicU64 = AtomicU64::new(0);

impl HubView {
    pub(super) fn render_installation_status(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors.clone();
        let mut footer = v_flex()
            .flex_none()
            .gap(px(6.))
            .px(px(12.))
            .py(px(8.))
            .border_t_1()
            .border_color(colors.border_variant);
        match &self.installation {
            InstallationState::Checking => {
                footer = footer.child(
                    h_flex()
                        .gap(px(6.))
                        .child(Spinner::new().size(IconSize::XSmall))
                        .child(LoadingLabel::new("Checking pi…").size(LabelSize::Small)),
                );
            }
            InstallationState::Ready(installation) => {
                let untested = installation.is_untested();
                let buttons = self.render_update_buttons(cx);
                footer = footer.child(
                    h_flex()
                        .gap(px(6.))
                        .child(self.render_pi_version(installation, untested))
                        .child(div().flex_1())
                        .children(buttons),
                );
            }
            InstallationState::Failed(error) => {
                let (color, label) = match error {
                    pi::CheckError::NotFound => (Color::Error, "pi not installed".to_string()),
                    pi::CheckError::VersionUnreadable { .. } => {
                        (Color::Error, "pi did not start".to_string())
                    }
                    pi::CheckError::Unsupported { installation }
                        if installation.version < pi::MIN_PI =>
                    {
                        (
                            Color::Warning,
                            format!("pi {} · update needed", installation.version),
                        )
                    }
                    pi::CheckError::Unsupported { installation } => (
                        Color::Accent,
                        format!("pi {} · not supported yet", installation.version),
                    ),
                };
                footer = footer.child(
                    h_flex()
                        .gap(px(6.))
                        .child(Indicator::dot(color))
                        .child(Label::new(label).size(LabelSize::Small).color(Color::Muted)),
                );
            }
        }
        // Upstream news sits under the pi row, whatever state pi is in. The
        // popover is anchored by its bottom edge, so it opens upward and stays
        // on screen at the bottom of the window.
        if let UpdateStatus::Upstream { version, url } =
            AutoUpdater::global(cx).read(cx).status().clone()
        {
            let chip = self
                .update_chip(
                    "upstream-release",
                    format!("upstream news {version}"),
                    false,
                    UpdatePopover::Upstream,
                    cx,
                )
                .tooltip(Tooltip::text(format!("Upstream {version}: {url}")));
            footer = footer.child(self.with_update_popover(chip, UpdatePopover::Upstream, cx));
        }
        footer
    }

    /// Shown instead of the main area while pi cannot be used: what is wrong
    /// and the exact next step, with commands ready to copy.
    pub(super) fn render_pi_setup(
        &self,
        error: &pi::CheckError,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let (icon, icon_color, title, text): (IconName, Color, String, String) = match error {
            pi::CheckError::NotFound => (
                IconName::Terminal,
                Color::Muted,
                "Install pi to get started".to_string(),
                "Pi GPUI is a window for the pi coding agent. Install pi once; your models, extensions and sessions are shared with the terminal.".to_string(),
            ),
            pi::CheckError::Unsupported { installation } if installation.version < pi::MIN_PI => (
                IconName::Warning,
                Color::Warning,
                "Update pi".to_string(),
                format!(
                    "pi {} is installed. This app needs pi {} or newer.",
                    installation.version,
                    pi::MIN_PI
                ),
            ),
            pi::CheckError::Unsupported { installation } => (
                IconName::Refresh,
                Color::Accent,
                format!("pi {}.{} is newer than this app", installation.version.major, installation.version.minor),
                format!(
                    "This version of Pi GPUI supports pi {}.x. A newer app version may support pi {}.",
                    pi::MIN_PI.major,
                    installation.version.major
                ),
            ),
            pi::CheckError::VersionUnreadable { .. } => (
                IconName::Warning,
                Color::Error,
                "Could not start pi".to_string(),
                "pi was found, but `pi --version` did not answer.".to_string(),
            ),
        };

        let command = |id: &'static str, label: &'static str, command: String| {
            let copy = command.clone();
            v_flex()
                .gap(px(6.))
                .child(
                    Label::new(label)
                        .size(LabelSize::XSmall)
                        .color(Color::Placeholder),
                )
                .child(
                    h_flex()
                        .gap(px(8.))
                        .pl(px(12.))
                        .pr(px(6.))
                        .py(px(6.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(colors.border_variant)
                        .bg(colors.code_block_background)
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .font_family(
                                    crate::settings::Settings::get(cx)
                                        .buffer_font_family
                                        .clone(),
                                )
                                .text_size(crate::settings::Settings::get(cx).scaled(12.5))
                                .text_color(colors.text)
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(command),
                        )
                        .child(Button::new(id, "Copy").style(ButtonStyle::Filled).on_click(
                            move |_, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.clone()))
                            },
                        )),
                )
                .into_any_element()
        };
        let hint = |text: String| {
            Label::new(text)
                .size(LabelSize::Small)
                .color(Color::Placeholder)
                .into_any_element()
        };
        let check_again = Button::new("setup-check-again", "Check again")
            .icon(IconName::Refresh)
            .style(ButtonStyle::Tinted(TintColor::Accent))
            .on_click(cx.listener(|this, _, _, cx| this.check_installation(cx)));
        let auto_check = h_flex()
            .gap(px(6.))
            .child(
                Icon::new(IconName::Refresh)
                    .size(IconSize::XSmall)
                    .color(Color::Placeholder),
            )
            .child(hint(
                "Also checks again when you return to the app".to_string(),
            ));

        let mut body: Vec<AnyElement> = Vec::new();
        let mut actions = h_flex().gap(px(12.)).mt(px(8.));
        let details: Option<String>;
        match error {
            pi::CheckError::NotFound => {
                body.push(command(
                    "copy-installer",
                    "Installer",
                    "curl -fsSL https://pi.dev/install.sh | sh".to_string(),
                ));
                body.push(command(
                    "copy-npm",
                    "Or with npm (Node.js 22.19+)",
                    "npm install -g --ignore-scripts @earendil-works/pi-coding-agent".to_string(),
                ));
                actions = actions.child(check_again).child(
                    Button::new("setup-docs", "pi documentation")
                        .on_click(|_, _, cx| cx.open_url("https://pi.dev")),
                );
                details = Some(
                    "Installed somewhere unusual? Set PI_EXECUTABLE to its path and reopen the app."
                        .to_string(),
                );
            }
            pi::CheckError::Unsupported { installation } if installation.version < pi::MIN_PI => {
                body.push(command(
                    "copy-update",
                    "Run in a terminal",
                    "pi update".to_string(),
                ));
                body.push(hint(
                    "Installed with npm? Run the npm install command again instead.".to_string(),
                ));
                actions = actions.child(check_again);
                details = Some(format!("Found {}", installation.executable.display()));
            }
            pi::CheckError::Unsupported { installation } => {
                actions = actions
                    .child(
                        Button::new("setup-app-update", "Check for Updates")
                            .icon(IconName::Refresh)
                            .style(ButtonStyle::Tinted(TintColor::Accent))
                            .on_click(|_, _, cx| {
                                AutoUpdater::global(cx)
                                    .update(cx, |updater, cx| updater.check(true, cx))
                            }),
                    )
                    .child(
                        Button::new("setup-check-pi", "Check pi again")
                            .on_click(cx.listener(|this, _, _, cx| this.check_installation(cx))),
                    );
                details = Some(format!(
                    "Found pi {} at {}",
                    installation.version,
                    installation.executable.display()
                ));
            }
            pi::CheckError::VersionUnreadable {
                executable,
                details: error,
            } => {
                body.push(command("copy-error", "Error", error.clone()));
                body.push(hint(
                    "pi needs Node.js 22.19 or newer on the same PATH.".to_string(),
                ));
                actions = actions.child(check_again);
                details = Some(format!("Found {}", executable.display()));
            }
        }
        let shows_auto_check = !matches!(
            error,
            pi::CheckError::Unsupported { installation } if installation.version >= pi::MIN_PI
        );

        div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .w(px(520.))
                    .gap(px(14.))
                    .child(
                        div()
                            .size(px(44.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(12.))
                            .border_1()
                            .border_color(colors.border_variant)
                            .bg(colors.elevated_surface_background)
                            .child(Icon::new(icon).size(IconSize::Medium).color(icon_color)),
                    )
                    .child(
                        v_flex()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(crate::settings::Settings::get(cx).scaled(20.))
                                    .line_height(crate::settings::Settings::get(cx).scaled(28.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title),
                            )
                            .child(Label::new(text).color(Color::Muted)),
                    )
                    .children(body)
                    .child(actions)
                    .when(shows_auto_check, |this| this.child(auto_check))
                    .when_some(details, |this, details| {
                        this.child(
                            div()
                                .pt(px(12.))
                                .border_t_1()
                                .border_color(colors.border_variant)
                                .child(hint(details)),
                        )
                    }),
            )
            .into_any_element()
    }

    pub(super) fn open_settings(
        &mut self,
        _: &OpenSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = Settings::get(cx).clone();
        let text_field =
            |value: SharedString, placeholder: &'static str, cx: &mut Context<Self>| {
                cx.new(|cx| {
                    let mut input = TextInput::single_line(placeholder, cx);
                    input.set_text(value, cx);
                    input
                })
            };
        self.search_open = false;
        if self.settings_page.is_none() {
            let profiles = settings
                .acp_profiles
                .iter()
                .map(|profile| Self::new_acp_profile_fields(profile, cx))
                .collect();
            self.settings_page = Some(SettingsPage {
                section: SettingsSection::default(),
                theme_scroll: ScrollHandle::new(),
                ui_font: text_field(settings.ui_font_family.clone(), ".SystemUIFont", cx),
                code_font: text_field(settings.buffer_font_family.clone(), "JetBrains Mono NL", cx),
                chat_width: text_field(
                    settings::chat_width_label(settings::chat_width_share(
                        settings.chat_width,
                        self.chat_room(),
                    ))
                    .into(),
                    "75%",
                    cx,
                ),
                plugin_fields: Default::default(),
                acp_profiles: profiles,
                acp_active: settings.acp_active.clone(),
                acp_test: AcpTest::Idle,
            });
            self.ensure_plugin_fields(cx);
        }
        self.ensure_providers(cx);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// The Settings page's left panel: one row per section, then pi's state.
    pub(super) fn render_settings_nav(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(page) = &self.settings_page else {
            return div().into_any_element();
        };
        let plugin_sections = self.plugins.read(cx).settings_sections();
        let current = effective_settings_section(&page.section, &plugin_sections);
        let item = |section: SettingsSection, cx: &mut Context<Self>| {
            let selected = section == current;
            let id = format!("settings-section:{}", section.key());
            let icon = section.icon();
            let title = section.title();
            ListItem::new(ElementId::Name(id.into()))
                .toggle_state(selected)
                .start_slot(Icon::new(icon).size(IconSize::Small).color(if selected {
                    Color::Default
                } else {
                    Color::Muted
                }))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let Some(page) = &mut this.settings_page else {
                        return;
                    };
                    let switched = page.section != section;
                    if switched {
                        page.section = section.clone();
                        cx.notify();
                    }
                    // Refresh the pi cache when the Version section opens;
                    // rendering every frame must not touch the network.
                    if switched && section == SettingsSection::Version {
                        this.check_pi_updates(cx);
                    }
                }))
                .child(Label::new(title).size(LabelSize::Small).color(if selected {
                    Color::Default
                } else {
                    Color::Muted
                }))
                .into_any_element()
        };
        let mut rows = vec![
            item(SettingsSection::Providers, cx),
            item(SettingsSection::Agent, cx),
            item(SettingsSection::Appearance, cx),
            item(SettingsSection::Notifications, cx),
            item(SettingsSection::Fonts, cx),
            item(SettingsSection::Version, cx),
        ];
        rows.extend(
            plugin_sections
                .iter()
                .map(|(name, _)| item(SettingsSection::Plugin(name.clone()), cx)),
        );
        v_flex()
            .size_full()
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scrollbar()
                    .px(px(6.))
                    .py(px(4.))
                    .children(rows),
            )
            .child(self.render_installation_status(cx))
            .into_any_element()
    }

    pub(super) fn render_settings_nav_header(&self, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .flex_none()
            .h(px(40.))
            .pl(px(12.))
            .pr(px(8.))
            .gap(px(6.))
            .child(
                Icon::new(IconName::Settings)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(
                Label::new("Settings")
                    .size(LabelSize::Small)
                    .weight(FontWeight::MEDIUM),
            )
            .child(div().flex_1())
            .child(
                IconButton::new("close-settings", IconName::Close)
                    .tooltip(Tooltip::text("Close settings"))
                    .on_click(cx.listener(|this, _, _, cx| this.close_settings(cx))),
            )
            .into_any_element()
    }

    /// A text field for every text or number plugin setting on the page.
    pub(super) fn ensure_plugin_fields(&mut self, cx: &mut Context<Self>) {
        let Some(page) = &self.settings_page else {
            return;
        };
        let settings = Settings::get(cx).clone();
        let missing: Vec<PluginSetting> = self
            .plugins
            .read(cx)
            .settings_sections()
            .into_iter()
            .flat_map(|(_, settings)| settings)
            .filter(|setting| {
                matches!(
                    setting.kind,
                    SettingKind::Text { .. } | SettingKind::Number { .. }
                ) && !page.plugin_fields.contains_key(&setting.full_key())
            })
            .collect();
        let mut fields = Vec::new();
        for setting in missing {
            let value = setting.text(&setting.value(&settings));
            let input = cx.new(|cx| {
                let placeholder = match &setting.kind {
                    SettingKind::Text { placeholder, .. } => placeholder.clone(),
                    _ => SharedString::default(),
                };
                let mut input = TextInput::single_line(placeholder, cx);
                input.set_text(value, cx);
                if matches!(setting.kind, SettingKind::Text { secret: true, .. }) {
                    input.set_masked(true, cx);
                }
                input
            });
            fields.push((setting.full_key(), input));
        }
        if let Some(page) = &mut self.settings_page {
            page.plugin_fields.extend(fields);
        }
    }

    /// Saves a plugin text or number field when it is confirmed or loses
    /// focus; a value that does not fit goes back to the saved one.
    pub(super) fn commit_plugin_field(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(input) = self
            .settings_page
            .as_ref()
            .and_then(|page| page.plugin_fields.get(key))
            .cloned()
        else {
            return;
        };
        let Some(setting) = self.plugins.read(cx).setting(key).cloned() else {
            return;
        };
        let current = setting.value(Settings::get(cx));
        let text = input.read(cx).text().to_string();
        match setting.parse_text(&text) {
            Some(value) if value != current => settings::set(cx, key, value),
            Some(_) => {}
            None => {
                let saved = setting.text(&current);
                input.update(cx, |input, cx| input.set_text(saved, cx));
                self.notice = Some((
                    format!("\"{text}\" does not fit {}.", setting.title),
                    Color::Warning,
                ));
                cx.notify();
            }
        }
    }

    pub(super) fn close_settings(&mut self, cx: &mut Context<Self>) {
        if let Some(page) = self.settings_page.take() {
            // A handshake in flight stops within a polling slice and reaps the
            // agent; its outcome is dropped with the page.
            page.acp_test.cancel();
            self.focus_active_chat = true;
            cx.notify();
        }
    }

    /// Saves a font field when it is confirmed or loses focus.
    pub(super) fn commit_font_field(&mut self, key: &'static str, cx: &mut Context<Self>) {
        let Some(page) = &self.settings_page else {
            return;
        };
        let input = if key == "ui_font_family" {
            &page.ui_font
        } else {
            &page.code_font
        };
        let text = input.read(cx).text().trim().to_string();
        let current = match key {
            "ui_font_family" => Settings::get(cx).ui_font_family.to_string(),
            _ => Settings::get(cx).buffer_font_family.to_string(),
        };
        if !text.is_empty() && text != current {
            settings::set(cx, key, json!(text));
        }
    }

    /// The fields of one ACP profile: on page open and for an added preset.
    fn new_acp_profile_fields(
        profile: &settings::AcpProfile,
        cx: &mut Context<Self>,
    ) -> AcpProfileFields {
        let single = |value: &str, placeholder: &'static str, cx: &mut Context<Self>| {
            let value = SharedString::from(value.to_string());
            cx.new(|cx| {
                let mut input = TextInput::single_line(placeholder, cx);
                input.set_text(value, cx);
                input
            })
        };
        let multiline = |value: &str, placeholder: &'static str, cx: &mut Context<Self>| {
            let value = SharedString::from(value.to_string());
            cx.new(|cx| {
                let mut input = TextInput::new(placeholder, cx);
                input.set_text(value, cx);
                input
            })
        };
        AcpProfileFields {
            name: single(&profile.name, "goose", cx),
            command: single(&profile.command, "goose", cx),
            args: single(&profile.args, "acp", cx),
            env: multiline(&profile.env, "KEY=VALUE", cx),
        }
    }

    /// The profiles as the fields show them, including unsaved edits.
    fn read_acp_profiles(page: &SettingsPage, cx: &gpui::App) -> Vec<settings::AcpProfile> {
        page.acp_profiles
            .iter()
            .map(|fields| settings::AcpProfile {
                name: fields.name.read(cx).text().trim().to_string(),
                command: fields.command.read(cx).text().trim().to_string(),
                args: fields.args.read(cx).text().trim().to_string(),
                env: fields.env.read(cx).text().to_string(),
            })
            .collect()
    }

    /// Writes the profile list and the active label when the fields differ
    /// from the saved settings. Values are written as typed: the Agent section
    /// reports an empty command or a bad env line instead of dropping it.
    fn save_acp_settings(&mut self, cx: &mut Context<Self>) {
        let Some(page) = &self.settings_page else {
            return;
        };
        let profiles = Self::read_acp_profiles(page, cx);
        let active = page.acp_active.clone();
        let (saved_profiles, saved_active) = {
            let current = Settings::get(cx);
            (current.acp_profiles.clone(), current.acp_active.clone())
        };
        if profiles != saved_profiles {
            let value = Value::Array(
                profiles
                    .iter()
                    .map(|profile| {
                        json!({
                            "name": &profile.name,
                            "command": &profile.command,
                            "args": &profile.args,
                            "env": &profile.env,
                        })
                    })
                    .collect(),
            );
            settings::set(cx, "acp_profiles", value);
        }
        if active != saved_active {
            settings::set(cx, "acp_active", json!(active));
        }
    }

    /// Saves a profile when one of its fields is confirmed or loses focus;
    /// renaming the active profile moves the active label with it.
    pub(super) fn commit_agent_profile(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(page) = &self.settings_page else {
            return;
        };
        let Some(profile) = Self::read_acp_profiles(page, cx).get(index).cloned() else {
            return;
        };
        let (saved_profiles, saved_active) = {
            let current = Settings::get(cx);
            (current.acp_profiles.clone(), current.acp_active.clone())
        };
        let was_active = saved_profiles
            .iter()
            .position(|profile| profile.label() == saved_active)
            == Some(index);
        let label = profile.label();
        self.save_acp_settings(cx);
        if was_active
            && label != saved_active
            && let Some(page) = self.settings_page.as_mut()
        {
            page.acp_active = label.clone();
            settings::set(cx, "acp_active", json!(label));
        }
    }

    /// Makes a profile the one new chats use.
    pub(super) fn select_acp_profile(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(page) = &self.settings_page else {
            return;
        };
        let Some(profile) = Self::read_acp_profiles(page, cx).get(index).cloned() else {
            return;
        };
        if let Some(page) = self.settings_page.as_mut() {
            page.acp_active = profile.label();
        }
        self.save_acp_settings(cx);
        cx.notify();
    }

    /// Adds a profile, optionally making it active (the rpi preset does).
    fn add_acp_profile(
        &mut self,
        profile: settings::AcpProfile,
        select: bool,
        cx: &mut Context<Self>,
    ) {
        let fields = Self::new_acp_profile_fields(&profile, cx);
        let Some(page) = self.settings_page.as_mut() else {
            return;
        };
        let label = profile.label();
        page.acp_profiles.push(fields);
        if select || page.acp_active.is_empty() {
            page.acp_active = label;
        }
        self.save_acp_settings(cx);
        cx.notify();
    }

    /// Adds pi-rust's ACP profile, or selects it when it is already there.
    pub(super) fn add_rpi_profile(&mut self, cx: &mut Context<Self>) {
        let preset = settings::AcpProfile::rpi();
        let label = preset.label();
        let existing = self.settings_page.as_ref().and_then(|page| {
            page.acp_profiles
                .iter()
                .position(|fields| fields.name.read(cx).text().trim() == label)
        });
        match existing {
            Some(index) => self.select_acp_profile(index, cx),
            None => self.add_acp_profile(preset, true, cx),
        }
    }

    /// Adds an empty profile for someone to fill in.
    pub(super) fn add_empty_acp_profile(&mut self, cx: &mut Context<Self>) {
        self.add_acp_profile(
            settings::AcpProfile {
                name: String::new(),
                command: String::new(),
                args: String::new(),
                env: String::new(),
            },
            false,
            cx,
        );
    }

    /// Removes a profile; the first remaining one becomes active when the
    /// removed profile was, and a running test of it is cancelled.
    pub(super) fn remove_acp_profile(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(page) = self.settings_page.as_mut() else {
            return;
        };
        if index >= page.acp_profiles.len() {
            return;
        }
        let removed = Self::read_acp_profiles(page, cx);
        let Some(removed) = removed.get(index) else {
            return;
        };
        let removed_label = removed.label();
        if page.acp_test.profile() == Some(index) {
            page.acp_test.cancel();
        }
        page.acp_profiles.remove(index);
        page.acp_test = std::mem::replace(&mut page.acp_test, AcpTest::Idle).after_remove(index);
        if page.acp_active == removed_label {
            page.acp_active = Self::read_acp_profiles(page, cx)
                .first()
                .map(settings::AcpProfile::label)
                .unwrap_or_default();
        }
        self.save_acp_settings(cx);
        cx.notify();
    }

    /// Starts the ACP service off the UI thread and sends `initialize`. The
    /// page keeps repainting while the agent answers; every outcome (success,
    /// error, timeout, and closing the page) stops and reaps the child.
    pub(super) fn test_acp_connection(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(page) = &self.settings_page else {
            return;
        };
        if page.acp_test.is_running() {
            return;
        }
        // Test what the fields show, even before they lose focus and save.
        let Some(profile) = Self::read_acp_profiles(page, cx).get(index).cloned() else {
            return;
        };
        // The active project is where the agent would run a session; Test
        // connection uses the same directory so a profile-relative command
        // behaves as it will in a chat.
        let cwd = self
            .active_chat
            .as_ref()
            .map(|chat| chat.read(cx).workspace().to_path_buf());
        let Some(page) = &mut self.settings_page else {
            return;
        };
        let id = NEXT_ACP_TEST.fetch_add(1, Ordering::Relaxed);
        let profile = match acp::ConnectionProfile::from_profile(&profile, cwd) {
            Ok(profile) => profile,
            Err(message) => {
                page.acp_test = AcpTest::Done {
                    profile: index,
                    report: acp::TestReport {
                        result: Err(acp::TestError::Configuration(message)),
                        stderr_tail: String::new(),
                    },
                };
                cx.notify();
                return;
            }
        };
        let cancel = Arc::new(AtomicBool::new(false));
        page.acp_test = AcpTest::Running {
            id,
            profile: index,
            cancel: cancel.clone(),
        };
        cx.notify();
        let (sender, receiver) = futures::channel::oneshot::channel();
        std::thread::spawn(move || {
            let report = acp::test_connection(&profile, acp::TEST_TIMEOUT, &cancel);
            let _ = sender.send(report);
        });
        cx.spawn(async move |this, cx| {
            let Ok(report) = receiver.await else {
                return;
            };
            this.update(cx, |this, cx| {
                let Some(page) = this.settings_page.as_mut() else {
                    return;
                };
                if !page.acp_test.is_running_id(id) {
                    return;
                }
                page.acp_test = AcpTest::Done {
                    profile: index,
                    report,
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// How much room the chat has for its column: the width of the pane the
    /// chat (or this page) sits in, measured when it was last drawn.
    pub(super) fn chat_room(&self) -> f32 {
        self.chat_pane
            .map(f32::from)
            .unwrap_or(settings::DEFAULT_CHAT_ROOM)
    }

    /// The width typed into the Settings page field: percent, or a share.
    pub(super) fn commit_chat_width(&mut self, cx: &mut Context<Self>) {
        let Some(page) = &self.settings_page else {
            return;
        };
        let room = self.chat_room();
        let typed = settings::parse_chat_share(&page.chat_width.read(cx).text());
        let current = settings::chat_width_share(Settings::get(cx).chat_width, room);
        let label = settings::chat_width_label(typed.unwrap_or(current));
        if let Some(share) = typed {
            let width = (share * room).round();
            if (width - Settings::get(cx).chat_width).abs() > 0.5 {
                settings::set(cx, "chat_width", json!(width));
            }
        }
        // Show what it settled on, also when the text was not a share. The
        // setting itself may only reach the app on its next poll, so label the
        // share that was typed, not the one still in memory.
        page.chat_width
            .update(cx, |input, cx| input.set_text(label, cx));
    }

    /// The ACP profiles: a card per service, with the active one marked. New
    /// chats start the active profile, so the list is the whole choice.
    fn render_acp_profiles(
        &self,
        page: &SettingsPage,
        _current: &Settings,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let profiles = Self::read_acp_profiles(page, cx);
        let labels: Vec<String> = profiles.iter().map(settings::AcpProfile::label).collect();
        let mut cards = Vec::with_capacity(profiles.len());
        for (index, profile) in profiles.iter().enumerate() {
            let active = if page.acp_active.is_empty() {
                index == 0
            } else {
                labels.get(index) == Some(&page.acp_active)
            };
            let input_box = |input: &Entity<TextInput>, cx: &mut Context<Self>| {
                div()
                    .w_full()
                    .overflow_hidden()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.editor_background)
                    .key_context(SETTINGS_FIELD_CONTEXT)
                    .on_action(cx.listener(move |this, _: &crate::chat::Submit, _, cx| {
                        this.commit_agent_profile(index, cx)
                    }))
                    .on_mouse_down_out(
                        cx.listener(move |this, _, _, cx| this.commit_agent_profile(index, cx)),
                    )
                    .child(input.clone())
                    .into_any_element()
            };
            let field = |title: &'static str, input: &Entity<TextInput>, cx: &mut Context<Self>| {
                v_flex()
                    .gap(px(4.))
                    .child(
                        Label::new(title)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(input_box(input, cx))
            };
            let title = match profile.name.trim() {
                "" => "New profile",
                name => name,
            };
            let chip = div()
                .id(ElementId::Name(format!("acp-active-{index}").into()))
                .flex_none()
                .h(px(24.))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(px(5.))
                .border_1()
                .border_color(if active {
                    colors.border
                } else {
                    colors.border_variant
                })
                .bg(if active {
                    colors.elevated_surface_background
                } else {
                    gpui::transparent_black()
                })
                .cursor_pointer()
                .hover(|style| style.bg(colors.ghost_element_hover))
                .on_click(cx.listener(move |this, _, _, cx| this.select_acp_profile(index, cx)))
                .child(
                    Label::new(if active { "Active" } else { "Use" })
                        .size(LabelSize::XSmall)
                        .color(if active { Color::Default } else { Color::Muted }),
                );
            let mut card = v_flex()
                .id(ElementId::Name(format!("acp-profile-{index}").into()))
                .w_full()
                .gap(px(8.))
                .p(px(12.))
                .rounded(px(8.))
                .border_1()
                .border_color(if active {
                    colors.border
                } else {
                    colors.border_variant
                })
                .bg(colors.element_background)
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .child(div().flex_1().min_w(px(0.)).child(
                            Label::new(title).truncate().color(if active {
                                Color::Default
                            } else {
                                Color::Muted
                            }),
                        ))
                        .child(chip)
                        .child(
                            Button::new(format!("acp-remove-{index}"), "Remove").on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.remove_acp_profile(index, cx)
                                }),
                            ),
                        ),
                )
                .child(field("Name", &page.acp_profiles[index].name, cx))
                .child(field("Command", &page.acp_profiles[index].command, cx))
                .child(field("Arguments", &page.acp_profiles[index].args, cx))
                .child(field("Environment", &page.acp_profiles[index].env, cx));
            if profile.command.trim().is_empty() {
                card = card.child(
                    Label::new("A command is required, like goose or rpi.")
                        .size(LabelSize::XSmall)
                        .color(Color::Error),
                );
            }
            if let Err(error) = settings::parse_env(&profile.env) {
                card = card.child(
                    Label::new(format!("Environment: {error}"))
                        .size(LabelSize::XSmall)
                        .color(Color::Error),
                );
            }
            let duplicated = !labels.is_empty()
                && labels
                    .iter()
                    .enumerate()
                    .any(|(other, label)| other != index && *label == labels[index]);
            if duplicated {
                card = card.child(
                    Label::new("Profile labels must be unique: the name, or the command when the name is empty.")
                        .size(LabelSize::XSmall)
                        .color(Color::Error),
                );
            }
            card = card.child(self.render_acp_test(index, &page.acp_test, cx));
            cards.push(card.into_any_element());
        }
        let mut block = v_flex()
            .w_full()
            .gap(px(10.))
            .py(px(12.))
            .border_b_1()
            .border_color(colors.border_variant)
            .child(
                Label::new("ACP profiles").size(LabelSize::Small).color(Color::Muted),
            )
            .child(
                Label::new(
                    "New chats start the profile marked Active. Each profile speaks the Agent Client Protocol over stdio; the rpi preset adds pi-rust (`rpi --acp`) with PI_CODING_AGENT_DIR prefilled.",
                )
                .size(LabelSize::Small)
                .color(Color::Muted),
            );
        if profiles.is_empty() {
            block = block.child(
                Label::new("An ACP service needs at least one profile.")
                    .size(LabelSize::XSmall)
                    .color(Color::Error),
            );
        }
        block
            .children(cards)
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(
                        Button::new("acp-add-profile", "Add profile")
                            .on_click(cx.listener(|this, _, _, cx| this.add_empty_acp_profile(cx))),
                    )
                    .child(
                        Button::new("acp-add-rpi", "Add rpi preset")
                            .style(ButtonStyle::Filled)
                            .on_click(cx.listener(|this, _, _, cx| this.add_rpi_profile(cx))),
                    ),
            )
            .into_any_element()
    }

    /// Test connection: the button, a spinner while the handshake runs, and
    /// the agent's summary or error with its stderr tail.
    fn render_acp_test(&self, index: usize, test: &AcpTest, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let buffer_font = Settings::get(cx).buffer_font_family.clone();
        let buffer_size = Settings::get(cx).scaled(11.);
        let button = |label: &'static str, cx: &mut Context<Self>| {
            Button::new(format!("acp-test-{index}"), label)
                .icon(IconName::Refresh)
                .on_click(cx.listener(move |this, _, _, cx| this.test_acp_connection(index, cx)))
        };
        let mut column = v_flex().gap(px(6.)).max_w(px(420.));
        match test {
            AcpTest::Idle => {
                column = column.child(button("Test connection", cx));
            }
            AcpTest::Running { profile, .. } if *profile != index => {
                column = column.child(button("Test connection", cx));
            }
            AcpTest::Running { .. } => {
                column = column.child(
                    h_flex()
                        .gap(px(6.))
                        .child(Spinner::new().size(IconSize::XSmall))
                        .child(LoadingLabel::new("Connecting…").size(LabelSize::Small)),
                );
            }
            AcpTest::Done { profile, .. } if *profile != index => {
                column = column.child(button("Test connection", cx));
            }
            AcpTest::Done { report, .. } => {
                column = column.child(button("Test again", cx));
                match &report.result {
                    Ok(result) => {
                        let headline = match &result.agent_info {
                            Some(info) => format!("{} {}", info.name, info.version),
                            None => "Connected".to_string(),
                        };
                        column = column
                            .child(
                                Label::new(format!(
                                    "{headline} · protocol {}",
                                    result.protocol_version
                                ))
                                .size(LabelSize::Small)
                                .color(Color::Success),
                            )
                            .child(
                                Label::new(result.capability_summary())
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            );
                    }
                    Err(error) => {
                        column = column.child(
                            Label::new(error.to_string())
                                .size(LabelSize::Small)
                                .color(Color::Error),
                        );
                    }
                }
                if !report.stderr_tail.is_empty() {
                    column = column
                        .child(
                            Label::new("The agent's stderr:")
                                .size(LabelSize::XSmall)
                                .color(Color::Placeholder),
                        )
                        .child(
                            div()
                                .id("acp-test-stderr")
                                .max_h(px(160.))
                                .overflow_y_scroll()
                                .p(px(6.))
                                .rounded(px(5.))
                                .bg(colors.element_background)
                                .font_family(buffer_font.clone())
                                .text_size(buffer_size)
                                .text_color(colors.text_muted)
                                .child(trailing_lines(&report.stderr_tail, 12)),
                        );
                }
            }
        }
        column.into_any_element()
    }

    /// Zed-style settings: each row explains a setting and changes it in
    /// place; the JSON file stays the source of truth and is one click away.
    pub(super) fn render_settings_page(
        &self,
        page: &SettingsPage,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let current = Settings::get(cx).clone();
        let room = self.chat_room();
        // The field follows the width, except while someone types into it.
        let focused = {
            let input = page.chat_width.read(cx);
            input.focus_handle(cx).is_focused(window)
        };
        if !focused {
            let label =
                settings::chat_width_label(settings::chat_width_share(current.chat_width, room));
            if page.chat_width.read(cx).text().as_ref() != label {
                page.chat_width
                    .update(cx, |input, cx| input.set_text(label, cx));
            }
        }
        let file = cx.global::<settings::SettingsFile>();
        let path = file.path.clone();
        let error = file.error.clone();

        let row = |title: SharedString, description: SharedString, control: AnyElement| {
            h_flex()
                .items_start()
                // A control that no longer fits beside the text drops below it
                // instead of running past the edge (a large ui_scale, a narrow page).
                .flex_wrap()
                .gap(px(24.))
                .py(px(12.))
                .border_b_1()
                .border_color(colors.border_variant)
                .child(
                    v_flex()
                        .flex_1()
                        .flex_basis(px(200.))
                        // A wide control (many themes) must not squeeze the
                        // text into a column of single letters.
                        .min_w(px(160.))
                        .gap(px(2.))
                        .child(Label::new(title))
                        .child(
                            Label::new(description)
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                )
                // Not shrinkable: its real width decides whether it wraps below.
                .child(div().flex_none().child(control))
                .into_any_element()
        };

        // A segmented control, as in Zed's settings.
        let segmented = |key: &'static str,
                         options: Vec<(Value, &'static str, bool)>,
                         cx: &mut Context<Self>| {
            h_flex()
                .p(px(2.))
                .gap(px(2.))
                .rounded(px(7.))
                .border_1()
                .border_color(colors.border_variant)
                .bg(colors.element_background)
                .children(options.into_iter().map(|(value, label, selected)| {
                    div()
                        .id(ElementId::Name(format!("{key}-{label}").into()))
                        .h(px(24.))
                        .px(px(10.))
                        .flex()
                        .items_center()
                        .rounded(px(5.))
                        .border_1()
                        .cursor_pointer()
                        .when(selected, |this| {
                            this.bg(colors.elevated_surface_background)
                                .border_color(colors.border)
                        })
                        .when(!selected, |this| {
                            this.border_color(gpui::transparent_black())
                                .hover(|style| style.bg(colors.ghost_element_hover))
                        })
                        .on_click(cx.listener(move |_, _, _, cx| {
                            settings::set(cx, key, value.clone());
                        }))
                        .child(Label::new(label).size(LabelSize::Small).color(if selected {
                            Color::Default
                        } else {
                            Color::Muted
                        }))
                }))
                .into_any_element()
        };
        let theme_control = segmented(
            "theme",
            [
                (settings::THEME_SYSTEM, "System"),
                (settings::THEME_LIGHT, "Ayu Light"),
                (settings::THEME_DARK, "Ayu Dark"),
            ]
            .into_iter()
            .map(|(value, label)| (json!(value), label, current.theme == value))
            .collect(),
            cx,
        );
        // A width typed into the file that is none of these selects nothing.
        let verbosity_control = segmented(
            "verbosity",
            [
                ("everything", "Everything"),
                ("balanced", "Balanced"),
                ("essentials", "Conversation"),
            ]
            .into_iter()
            .map(|(value, label)| (json!(value), label, current.verbosity == value))
            .collect(),
            cx,
        );
        let notifications_control = segmented(
            "notifications",
            [
                ("always", "Always"),
                ("background", "In background"),
                ("off", "Off"),
            ]
            .into_iter()
            .map(|(value, label)| (json!(value), label, current.notifications == value))
            .collect(),
            cx,
        );
        let permission_control = segmented(
            "permission_mode",
            [
                ("ask", "Ask"),
                ("edits", "Edits"),
                ("auto", "Auto"),
                ("plan", "Plan"),
                ("full", "Full"),
            ]
            .into_iter()
            .map(|(value, label)| (json!(value), label, current.permission_mode == value))
            .collect(),
            cx,
        );
        let agent_kind_control = segmented(
            "agent_kind",
            [
                (settings::AGENT_PI, "pi"),
                (settings::AGENT_ACP, "ACP service"),
            ]
            .into_iter()
            .map(|(value, label)| (json!(value), label, current.agent_kind == value))
            .collect(),
            cx,
        );
        // The slider has three stops, a third, a half and all of it; any other
        // width comes from the field here or from dragging the chat's edges.
        let width_control = {
            let track: Rc<Cell<Bounds<Pixels>>> = Rc::new(Cell::new(Bounds::default()));
            let (knob_size, track_width) = (
                Settings::get(cx).scaled(KNOB),
                Settings::get(cx).scaled(CHAT_WIDTH_TRACK),
            );
            let (knob_size, track_width) = (f32::from(knob_size), f32::from(track_width));
            let share = settings::chat_width_share(current.chat_width, room);
            let knob = ((share - settings::MIN_CHAT_WIDTH_SHARE)
                / (1. - settings::MIN_CHAT_WIDTH_SHARE))
                .clamp(0., 1.);
            let travel = (track_width - knob_size).max(1.);
            let measure = track.clone();
            let slider = div()
                .id("chat-width-slider")
                .relative()
                .h(px(knob_size + 8.))
                .w(px(track_width))
                .cursor(CursorStyle::PointingHand)
                .on_mouse_down(MouseButton::Left, {
                    let track = track.clone();
                    cx.listener(move |_, event: &MouseDownEvent, _, cx| {
                        set_preset_width(event.position.x, track.get(), room, cx)
                    })
                })
                .on_mouse_move({
                    let track = track.clone();
                    cx.listener(move |_, event: &MouseMoveEvent, _, cx| {
                        if event.pressed_button == Some(MouseButton::Left) {
                            set_preset_width(event.position.x, track.get(), room, cx)
                        }
                    })
                })
                .child(
                    div()
                        .absolute()
                        .top(px((knob_size + 8. - 4.) / 2.))
                        .left(px(knob_size / 2.))
                        .right(px(knob_size / 2.))
                        .h(px(4.))
                        .rounded_full()
                        .bg(colors.element_background),
                )
                .children([0., 0.25, 1.].map(|step| {
                    div()
                        .absolute()
                        .top(px((knob_size + 8. - 4.) / 2.))
                        .left(px(KNOB / 2. + step * travel - 2.))
                        .size(px(4.))
                        .rounded_full()
                        .bg(colors.border)
                }))
                .child(
                    div()
                        .absolute()
                        .top(px(4.))
                        .left(px(knob * travel))
                        .size(px(knob_size))
                        .rounded_full()
                        .bg(colors.elevated_surface_background)
                        .border_1()
                        .border_color(colors.border),
                );
            let field = div()
                .w(Settings::get(cx).scaled(64.))
                .overflow_hidden()
                .rounded(px(6.))
                .border_1()
                .border_color(colors.border)
                .bg(colors.editor_background)
                .key_context(SETTINGS_FIELD_CONTEXT)
                .on_action(
                    cx.listener(|this, _: &crate::chat::Submit, _, cx| this.commit_chat_width(cx)),
                )
                .on_mouse_down_out(cx.listener(|this, _, _, cx| this.commit_chat_width(cx)))
                .child(page.chat_width.clone());
            h_flex()
                .gap(px(10.))
                .items_center()
                // The slider measures itself once painted: the press maps a
                // pointer position to a share of the track.
                .on_children_prepainted(move |bounds, _, _| {
                    if let Some(bounds) = bounds.first() {
                        measure.set(*bounds)
                    }
                })
                .child(slider)
                .child(field)
                .into_any_element()
        };

        let plugin_sections = self.plugins.read(cx).settings_sections();
        let section = effective_settings_section(&page.section, &plugin_sections);
        let user_themes = cx.global::<settings::UserThemes>();
        let themes_directory = user_themes.directory.clone();
        // Only the Appearance section draws the cards, and deriving a theme's
        // colors is the expensive part: skip it on every other section.
        let themes: Vec<(SharedString, crate::ui::Theme)> =
            if section == SettingsSection::Appearance {
                user_themes
                    .themes
                    .iter()
                    .map(|theme| (theme.name.clone(), theme.theme()))
                    .collect()
            } else {
                Vec::new()
            };
        let theme_problems: Vec<String> = user_themes
            .theme_error
            .iter()
            .cloned()
            .chain(
                user_themes
                    .errors
                    .iter()
                    .map(|error| format!("Theme not loaded: {error}")),
            )
            .collect();
        let theme_cards = (!themes.is_empty()).then(|| {
            let card = |name: SharedString, theme: &crate::ui::Theme, cx: &mut Context<Self>| {
                let selected = current.theme.eq_ignore_ascii_case(&name);
                let dark = theme.is_dark();
                let preview = &theme.colors;
                let bar = |width: f32, color: gpui::Hsla, opacity: f32| {
                    div()
                        .w(px(width))
                        .h(px(3.))
                        .rounded_full()
                        .bg(color)
                        .opacity(opacity)
                };
                div()
                    .id(ElementId::Name(format!("user-theme-{name}").into()))
                    .w(px(200.))
                    .h(px(58.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(8.))
                    .rounded(px(8.))
                    .border_1()
                    .cursor_pointer()
                    .when(selected, |this| {
                        this.border_color(colors.text_accent)
                            .bg(colors.ghost_element_selected)
                    })
                    .when(!selected, |this| {
                        this.border_color(colors.border_variant)
                            .hover(|style| style.bg(colors.ghost_element_hover))
                    })
                    .on_click({
                        let name = name.clone();
                        cx.listener(move |_, _, _, cx| {
                            settings::set(cx, "theme", json!(name.to_string()));
                        })
                    })
                    .child(
                        div()
                            .flex_none()
                            .w(px(40.))
                            .h(px(42.))
                            .rounded(px(5.))
                            .border_1()
                            .border_color(preview.border_variant)
                            .bg(preview.editor_background)
                            .p(px(6.))
                            .child(
                                v_flex()
                                    .gap(px(3.))
                                    .child(bar(22., preview.text, 0.65))
                                    .child(bar(16., preview.text, 0.45))
                                    .child(bar(20., preview.text, 0.45))
                                    .child(
                                        div()
                                            .w(px(4.))
                                            .h(px(4.))
                                            .rounded_full()
                                            .bg(preview.text_accent),
                                    ),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(0.))
                            .gap(px(1.))
                            .child(
                                Label::new(name)
                                    .size(LabelSize::Small)
                                    .truncate()
                                    .color(Color::Default),
                            )
                            .child(
                                Label::new(if dark { "Dark" } else { "Light" })
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            ),
                    )
                    .when(selected, |this| {
                        this.child(
                            Icon::new(IconName::Check)
                                .size(IconSize::XSmall)
                                .color(Color::Accent),
                        )
                    })
                    .into_any_element()
            };
            let mut rows: Vec<AnyElement> = Vec::new();
            for pair in themes.chunks(2) {
                let mut row = h_flex().gap(px(10.));
                for (name, theme) in pair {
                    row = row.child(card(name.clone(), theme, cx));
                }
                rows.push(row.into_any_element());
            }
            let list = v_flex()
                .id("theme-cards")
                .w(px(410.))
                .max_h(px(190.))
                .gap(px(8.))
                .overflow_y_scroll()
                .track_scroll(&page.theme_scroll)
                .children(rows);
            div()
                .relative()
                .w(px(410.))
                .max_h(px(190.))
                .child(list)
                // Always visible: six of thirteen themes fit, and a hidden
                // scrollbar reads as "this is all there is".
                .child(Scrollbar::vertical(&page.theme_scroll).mode(ScrollbarMode::Always))
        });
        let custom_control = v_flex()
            .w(px(410.))
            .gap(px(8.))
            .children(theme_cards)
            .child(
                h_flex()
                    .justify_end()
                    .gap(px(6.))
                    .child(
                        Button::new("new-theme", "New theme")
                            .icon(IconName::Plus)
                            .on_click(cx.listener(
                                |this, _, _, cx| match settings::create_theme_file() {
                                    Ok((path, name)) => {
                                        settings::set(cx, "theme", json!(name));
                                        open_in_editor(&path);
                                    }
                                    Err(error) => {
                                        this.notice = Some((
                                            format!("Could not create a theme: {error}"),
                                            Color::Warning,
                                        ));
                                        cx.notify();
                                    }
                                },
                            )),
                    )
                    .child(
                        IconButton::new("open-themes-folder", IconName::FolderOpen)
                            .tooltip(Tooltip::text("Open the themes folder"))
                            .on_click(move |_, _, _| {
                                std::fs::create_dir_all(&themes_directory).ok();
                                platform::reveal_in_file_manager(&themes_directory);
                            }),
                    ),
            )
            .into_any_element();
        let themes_label = store::display_path(&settings::themes_directory());
        let theme_banner = (!theme_problems.is_empty()).then(|| {
            v_flex()
                .mt(px(8.))
                .gap(px(4.))
                .px(px(12.))
                .py(px(8.))
                .rounded(px(6.))
                .bg(colors.warning_background)
                .children(theme_problems.into_iter().map(|problem| {
                    h_flex()
                        .gap(px(8.))
                        .child(
                            Icon::new(IconName::Warning)
                                .size(IconSize::XSmall)
                                .color(Color::Warning),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(Label::new(problem).size(LabelSize::Small)),
                        )
                }))
        });

        let stepper = |key: &'static str, value: f32, cx: &mut Context<Self>| {
            let step = |delta: f32| {
                move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                    let next = (value + delta).clamp(8., 32.);
                    settings::set(cx, key, json!(next as u64));
                }
            };
            let width = Settings::get(cx).scaled(44.);
            h_flex()
                .gap(px(4.))
                .child(
                    IconButton::new(
                        ElementId::Name(format!("{key}-down").into()),
                        IconName::Dash,
                    )
                    .tooltip(Tooltip::text("Smaller"))
                    .on_click(step(-1.)),
                )
                .child(
                    div()
                        .w(width)
                        .flex()
                        .justify_center()
                        .child(Label::new(format!("{} px", value as u64))),
                )
                .child(
                    IconButton::new(ElementId::Name(format!("{key}-up").into()), IconName::Plus)
                        .tooltip(Tooltip::text("Larger"))
                        .on_click(step(1.)),
                )
                .into_any_element()
        };

        // Whole-interface zoom: every text size is multiplied by this.
        let scale_stepper = {
            let value = current.ui_scale;
            let step = move |delta: f32| {
                move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                    let next = (((value + delta).clamp(0.8, 1.5)) * 10.).round() / 10.;
                    settings::set(cx, "ui_scale", json!(next));
                }
            };
            h_flex()
                .gap(px(4.))
                .child(
                    IconButton::new(ElementId::Name("ui_scale-down".into()), IconName::Dash)
                        .tooltip(Tooltip::text("Smaller"))
                        .on_click(step(-0.1)),
                )
                .child(
                    div()
                        .w(Settings::get(cx).scaled(44.))
                        .flex()
                        .justify_center()
                        .child(Label::new(format!("{}%", (value * 100.).round() as u64))),
                )
                .child(
                    IconButton::new(ElementId::Name("ui_scale-up".into()), IconName::Plus)
                        .tooltip(Tooltip::text("Larger"))
                        .on_click(step(0.1)),
                )
                .into_any_element()
        };

        let field = |key: &'static str, input: &Entity<TextInput>, cx: &mut Context<Self>| {
            div()
                .w(px(220.))
                .overflow_hidden()
                .rounded(px(6.))
                .border_1()
                .border_color(colors.border)
                .bg(colors.editor_background)
                .key_context(SETTINGS_FIELD_CONTEXT)
                .on_action(cx.listener(move |this, _: &crate::chat::Submit, _, cx| {
                    this.commit_font_field(key, cx)
                }))
                .on_mouse_down_out(
                    cx.listener(move |this, _, _, cx| this.commit_font_field(key, cx)),
                )
                .child(input.clone())
                .into_any_element()
        };

        let (section_title, section_description): (SharedString, SharedString) = match &section {
            SettingsSection::Providers => (
                "Model providers".into(),
                "Log pi in to a provider with an account or an API key, like /login in pi's terminal. pi does the sign-in and keeps the credentials in ~/.pi/agent/auth.json; the app never reads them.".into(),
            ),
            SettingsSection::Agent => (
                "Agent".into(),
                "New chats use pi, the agent this app ships with, or an ACP service such as goose. Sessions and permissions are managed by the agent, and the agent's own configuration (for goose, `goose configure`) sets its providers and keys.".into(),
            ),
            SettingsSection::Appearance => (
                "Appearance".into(),
                "The theme, how much of pi's work the transcript shows, and how wide the chat column is.".into(),
            ),
            SettingsSection::Notifications => (
                "Notifications".into(),
                "When the app tells you that a run finished or pi needs an answer.".into(),
            ),
            SettingsSection::Fonts => (
                "Fonts".into(),
                "Font families and text sizes for the interface, the conversation and code.".into(),
            ),
            SettingsSection::Version => (
                "Version".into(),
                "This fork's own versioning, the installed pi, and what is new upstream. Upstream is watched for news only; nothing is installed.".into(),
            ),
            SettingsSection::Plugin(name) => (
                name.clone(),
                format!("Settings that {name} declares in its plugin manifest.").into(),
            ),
        };

        // Only the selected section's rows are built: a theme problem or a
        // provider login lives on its own page, not under every section.
        let mut rows: Vec<AnyElement> = Vec::new();
        match &section {
            SettingsSection::Providers => rows.extend(self.render_providers(cx)),
            SettingsSection::Agent => {
                let acp = current.agent_kind == settings::AGENT_ACP;
                rows.push(row(
                    "Agent".into(),
                    "Which agent new chats use. Changing it applies to chats opened from now on; chats that are already running keep their agent.".into(),
                    agent_kind_control,
                ));
                if acp {
                    rows.push(self.render_acp_profiles(page, &current, cx));
                }
            }
            SettingsSection::Appearance => {
                rows.push(row(
                    "Theme".into(),
                    "System follows the system light or dark mode and switches between the two Ayu themes.".into(),
                    theme_control,
                ));
                rows.push(row(
                    "More themes".into(),
                    format!(
                        "Themes that ship with the app, plus JSON files in {themes_label}. Six colors are enough; Zed themes work too. Edits apply on save."
                    )
                    .into(),
                    custom_control,
                ));
                rows.extend(theme_banner.map(IntoElement::into_any_element));
                rows.push(row(
                    "Detail level".into(),
                    "How much of pi's work the transcript shows: every tool call open, one quiet line per step, or only the conversation (failed steps stay).".into(),
                    verbosity_control,
                ));
                rows.push(row(
                    "Permissions, experience and autopilot are per chat".into(),
                    "The modes below are the default for chats you open from now on. An open chat keeps its own, changed with the chips in its composer."
                        .into(),
                    permission_control,
                ));
                rows.push(row(
                    "Chat width".into(),
                    "How wide the column of the messages and the message field is: a panel opening beside the chat leaves the width in pixels alone and changes the share of the room it takes, and the column is never less than half that room. Drag the edges of the chat, type a share here, or move the slider, which jumps to a half, three quarters or all of it."
                        .into(),
                    width_control,
                ));
            }
            SettingsSection::Notifications => rows.push(row(
                "Desktop notifications".into(),
                "A notification when a run finishes or pi asks a question: always, only while the window is in the background, or never. macOS asks for permission the first time."
                    .into(),
                notifications_control,
            )),
            SettingsSection::Fonts => {
                rows.push(row(
                    "Interface font".into(),
                    "Font family of the whole interface. \".SystemUIFont\" is the system font.".into(),
                    field("ui_font_family", &page.ui_font, cx),
                ));
                rows.push(row(
                    "Interface scale".into(),
                    "All text of the interface at once, like zooming a page. Also ui_scale in settings.json."
                        .into(),
                    scale_stepper,
                ));
                rows.push(row(
                    "Message size".into(),
                    "Text size of your messages and the agent's answers.".into(),
                    stepper("agent_font_size", current.agent_font_size, cx),
                ));
                rows.push(row(
                    "Code font".into(),
                    "Font family of code blocks, tool output and inline code.".into(),
                    field("buffer_font_family", &page.code_font, cx),
                ));
                rows.push(row(
                    "Code size".into(),
                    "Text size of code blocks and tool output.".into(),
                    stepper("buffer_font_size", current.buffer_font_size, cx),
                ));
            }
            SettingsSection::Version => {
                let status = AutoUpdater::global(cx).read(cx).status().clone();
                let installed = match &self.installation {
                    InstallationState::Ready(installation) => Some(installation.version),
                    _ => None,
                };
                let pi_news = super::updater::pi_update_news(installed, self.pi_updates.pi);
                let base_line = crate::pi::Version::find_in(UPSTREAM_BASE)
                    .map(|version| format!("{}.{}", version.major, version.minor))
                    .unwrap_or_else(|| UPSTREAM_BASE.to_string());
                let own_line = format!(
                    "{}.{}",
                    env!("CARGO_PKG_VERSION_MAJOR"),
                    env!("CARGO_PKG_VERSION_MINOR")
                );
                rows.push(row(
                    "App version".into(),
                    format!(
                        "Pi GPUI is a fork with its own version, independent of the upstream {base_line}.x line."
                    )
                    .into(),
                    Label::new(format!("Pi GPUI {}", env!("CARGO_PKG_VERSION")))
                        .weight(FontWeight::MEDIUM)
                        .into_any_element(),
                ));
                rows.push(row(
                    "Release line".into(),
                    "This fork numbers its own releases. They do not follow upstream's numbers, and an upstream release never changes this line."
                        .into(),
                    Label::new(format!("{own_line}.x"))
                        .weight(FontWeight::MEDIUM)
                        .into_any_element(),
                ));
                let mut pi_control = v_flex()
                    .items_end()
                    .gap(px(6.))
                    .child(
                        Label::new(match installed {
                            Some(version) => format!("pi {version}"),
                            None => "pi not installed".to_string(),
                        })
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                    );
                if let Some(label) = &self.pi_updating {
                    pi_control = pi_control.child(
                        h_flex()
                            .gap(px(4.))
                            .child(Spinner::new().size(IconSize::XSmall))
                            .child(LoadingLabel::new(label.clone()).size(LabelSize::XSmall)),
                    );
                } else if let Some(latest) = pi_news {
                    let compatibility = pi_updates::compatibility(latest);
                    let allowed = compatibility != pi_updates::PiCompatibility::NeedsAppUpdate;
                    pi_control = pi_control.child(
                        Button::new("update-pi-version", format!("Update pi to {latest}"))
                            .style(ButtonStyle::Tinted(TintColor::Accent))
                            .disabled(!allowed)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.run_pi_update(
                                    format!("Updating pi to {latest}"),
                                    Vec::new(),
                                    cx,
                                );
                            })),
                    );
                    let note = match compatibility {
                        pi_updates::PiCompatibility::Supported => None,
                        pi_updates::PiCompatibility::Untested => Some(format!(
                            "Not tested with this app yet (tested up to {}.{}.x).",
                            pi::TESTED_PI.major,
                            pi::TESTED_PI.minor
                        )),
                        pi_updates::PiCompatibility::NeedsAppUpdate => Some(format!(
                            "This app supports pi {}.x; update Pi GPUI first.",
                            pi::MIN_PI.major
                        )),
                    };
                    if let Some(note) = note {
                        pi_control = pi_control.child(
                            Label::new(note).size(LabelSize::XSmall).color(if allowed {
                                Color::Warning
                            } else {
                                Color::Error
                            }),
                        );
                    }
                }
                rows.push(row(
                    "pi".into(),
                    "The pi coding agent this build runs. The version shown here is the one installed right now; only a newer pi is offered as an update."
                        .into(),
                    pi_control.into_any_element(),
                ));
                rows.push(row(
                    "Upstream base".into(),
                    format!(
                        "The upstream code this build includes. Upstream is watched for news only; nothing from {UPSTREAM_REPOSITORY} is downloaded or installed."
                    )
                    .into(),
                    Label::new(UPSTREAM_BASE)
                        .weight(FontWeight::MEDIUM)
                        .into_any_element(),
                ));
                let status_color = match &status {
                    UpdateStatus::Failed(_) => Color::Warning,
                    _ => Color::Muted,
                };
                let mut buttons = h_flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        Button::new("check-for-news", "Check for news")
                            .style(ButtonStyle::Filled)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.check_pi_updates(cx);
                                AutoUpdater::global(cx)
                                    .update(cx, |updater, cx| updater.check(true, cx));
                            })),
                    );
                if let UpdateStatus::Upstream { version, .. } = &status {
                    let compare = super::updater::upstream_compare_url(version);
                    buttons = buttons
                        .child(
                            Button::new("compare-upstream-settings", "Compare on GitHub")
                                .on_click(move |_, _, cx| cx.open_url(&compare)),
                        )
                        .child(
                            Button::new("review-upstream-settings", "Mark as reviewed")
                                .style(ButtonStyle::Tinted(TintColor::Accent))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.update_popover = None;
                                    AutoUpdater::global(cx)
                                        .update(cx, |updater, cx| updater.mark_reviewed(cx));
                                })),
                        );
                }
                rows.push(row(
                    "Upstream news".into(),
                    "What is new in upstream. Asking refreshes pi availability and looks at GitHub releases; nothing is installed automatically.".into(),
                    v_flex()
                        .items_end()
                        .gap(px(8.))
                        .child(
                            Label::new(update_status_label(&status))
                                .size(LabelSize::Small)
                                .color(status_color),
                        )
                        .child(buttons)
                        .into_any_element(),
                ));
            }
            SettingsSection::Plugin(name) => {
                if let Some((_, settings)) = plugin_sections
                    .iter()
                    .find(|(plugin, _)| plugin == name)
                {
                    for setting in settings {
                        let control = self.render_plugin_setting(page, setting, &current, cx);
                        rows.push(row(
                            setting.title.clone(),
                            setting.description.clone().unwrap_or_default(),
                            control,
                        ));
                    }
                }
            }
        }

        let path_label = store::display_path(&path);
        let header = h_flex()
            .gap(px(12.))
            .child(
                v_flex()
                    .flex_1()
                    .min_w(px(0.))
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(crate::settings::Settings::get(cx).scaled(20.))
                            .line_height(crate::settings::Settings::get(cx).scaled(28.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(section_title),
                    )
                    .child(
                        Label::new(section_description)
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new(format!(
                            "Saved in {path_label}. The file is the source of truth; edits apply on save."
                        ))
                        .size(LabelSize::XSmall)
                        .color(Color::Placeholder),
                    ),
            )
            .child(
                Button::new("open-settings-file", "Open settings.json")
                    .icon(IconName::File)
                    .style(ButtonStyle::Filled)
                    .on_click({
                        let path = path.clone();
                        move |_, _, _| open_in_editor(&path)
                    }),
            );

        let error_banner = error.map(|error| {
            h_flex()
                .mt(px(16.))
                .gap(px(8.))
                .px(px(12.))
                .py(px(8.))
                .rounded(px(6.))
                .bg(colors.error_background)
                .child(Icon::new(IconName::Warning).size(IconSize::XSmall).color(Color::Error))
                .child(
                    div().flex_1().min_w(px(0.)).child(
                        Label::new(format!(
                            "settings.json could not be read, the previous settings stay in effect: {error}"
                        ))
                        .size(LabelSize::Small),
                    ),
                )
        });

        div()
            .id(ElementId::Name(
                format!("settings-page:{}", section.key()).into(),
            ))
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(720.))
                    .mx_auto()
                    .px(px(32.))
                    .py(px(28.))
                    .child(header)
                    .children(error_banner)
                    .children(rows),
            )
            .into_any_element()
    }

    /// The control of one plugin setting: a switch, choices, or a field.
    pub(super) fn render_plugin_setting(
        &self,
        page: &SettingsPage,
        setting: &PluginSetting,
        current: &Settings,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let key = setting.full_key();
        let value = setting.value(current);
        match &setting.kind {
            SettingKind::Boolean => {
                let on = value.as_bool().unwrap_or(false);
                div()
                    .id(ElementId::Name(format!("plugin-setting:{key}").into()))
                    .w(px(34.))
                    .h(px(20.))
                    .p(px(2.))
                    .flex()
                    .items_center()
                    .when(on, |this| this.justify_end())
                    .rounded_full()
                    .border_1()
                    .cursor_pointer()
                    .map(|this| {
                        if on {
                            this.bg(colors.text_accent).border_color(colors.text_accent)
                        } else {
                            this.bg(colors.element_background)
                                .border_color(colors.border)
                        }
                    })
                    .child(div().size(px(14.)).rounded_full().bg(if on {
                        colors.editor_background
                    } else {
                        colors.icon_muted
                    }))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        settings::set(cx, &key, json!(!on));
                    }))
                    .into_any_element()
            }
            SettingKind::Select(options) => h_flex()
                .flex_wrap()
                .min_w(px(0.))
                .p(px(2.))
                .gap(px(2.))
                .rounded(px(7.))
                .border_1()
                .border_color(colors.border_variant)
                .bg(colors.element_background)
                .children(options.iter().enumerate().map(|(index, (option, label))| {
                    let selected = *option == value;
                    let key = key.clone();
                    let option = option.clone();
                    div()
                        .id(ElementId::Name(
                            format!("plugin-setting:{key}:{index}").into(),
                        ))
                        .h(px(24.))
                        .px(px(10.))
                        .flex()
                        .items_center()
                        .rounded(px(5.))
                        .border_1()
                        .cursor_pointer()
                        .when(selected, |this| {
                            this.bg(colors.elevated_surface_background)
                                .border_color(colors.border)
                        })
                        .when(!selected, |this| {
                            this.border_color(gpui::transparent_black())
                                .hover(|style| style.bg(colors.ghost_element_hover))
                        })
                        .on_click(cx.listener(move |_, _, _, cx| {
                            settings::set(cx, &key, option.clone());
                        }))
                        .child(Label::new(label.clone()).size(LabelSize::Small).color(
                            if selected {
                                Color::Default
                            } else {
                                Color::Muted
                            },
                        ))
                }))
                .into_any_element(),
            SettingKind::Text { .. } | SettingKind::Number { .. } => {
                let Some(input) = page.plugin_fields.get(&key) else {
                    return div().into_any_element();
                };
                let width = if matches!(setting.kind, SettingKind::Number { .. }) {
                    px(100.)
                } else {
                    px(220.)
                };
                let submit_key = key.clone();
                div()
                    .w(width)
                    .overflow_hidden()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.editor_background)
                    .key_context(SETTINGS_FIELD_CONTEXT)
                    .on_action(cx.listener(move |this, _: &crate::chat::Submit, _, cx| {
                        this.commit_plugin_field(&submit_key, cx)
                    }))
                    .on_mouse_down_out(
                        cx.listener(move |this, _, _, cx| this.commit_plugin_field(&key, cx)),
                    )
                    .child(input.clone())
                    .into_any_element()
            }
        }
    }
}

/// What the page shows: the selected section, or Appearance when the plugin
/// that owned it is no longer loaded.
fn effective_settings_section(
    section: &SettingsSection,
    plugin_sections: &[(SharedString, Vec<PluginSetting>)],
) -> SettingsSection {
    match section {
        SettingsSection::Plugin(name)
            if !plugin_sections.iter().any(|(plugin, _)| plugin == name) =>
        {
            SettingsSection::Appearance
        }
        other => other.clone(),
    }
}

/// The last `count` lines of `text`, for a stderr box that stays small.
fn trailing_lines(text: &str, count: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(count);
    lines[start..].join("\n")
}

/// The updater's state for the Version section, in plain words.
fn update_status_label(status: &UpdateStatus) -> String {
    match status {
        UpdateStatus::Idle => "Not checked yet".to_string(),
        UpdateStatus::Checking => "Checking…".to_string(),
        UpdateStatus::Upstream { version, .. } => format!("Upstream v{version} is out"),
        UpdateStatus::Downloading(version) => format!("Downloading v{version}…"),
        UpdateStatus::Ready(version) => format!("v{version} is ready to install"),
        UpdateStatus::UpToDate => "No upstream news".to_string(),
        UpdateStatus::Failed(error) => format!("Check failed: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pi::Version;

    #[test]
    fn update_status_reads_in_plain_words() {
        assert_eq!(update_status_label(&UpdateStatus::Idle), "Not checked yet");
        assert_eq!(update_status_label(&UpdateStatus::Checking), "Checking…");
        assert_eq!(
            update_status_label(&UpdateStatus::UpToDate),
            "No upstream news"
        );
        assert_eq!(
            update_status_label(&UpdateStatus::Upstream {
                version: Version {
                    major: 0,
                    minor: 2,
                    patch: 18,
                },
                url: "https://example.test".to_string(),
            }),
            "Upstream v0.2.18 is out"
        );
        assert_eq!(
            update_status_label(&UpdateStatus::Failed("offline".to_string())),
            "Check failed: offline"
        );
    }
}
