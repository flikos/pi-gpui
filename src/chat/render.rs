//! Rendering: transcript rows, the composer, overlays and the column.

use super::*;

impl ChatView {
    pub(super) fn render_connection_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(auth) = &self.auth {
            return Some(self.render_auth_banner(auth, cx));
        }
        let message = match &self.connection {
            Connection::Failed(message)
            | Connection::Exited(message)
            | Connection::NeedsAuth(message) => message.clone(),
            Connection::Ready(_) => return None,
        };
        let colors = cx.theme().colors.clone();
        Some(
            h_flex()
                .items_start()
                .gap(px(8.))
                .mx(px(16.))
                .mt(px(12.))
                .px(px(12.))
                .py(px(10.))
                .rounded(px(6.))
                .border_1()
                .border_color(colors.error.opacity(0.4))
                .bg(colors.error_background)
                .child(
                    div()
                        .pt(px(2.))
                        .child(Icon::new(IconName::Warning).color(Color::Error)),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .gap(px(8.))
                        .child(Label::new(message).size(LabelSize::Small))
                        .child(
                            h_flex().child(
                                Button::new(
                                    "restart-agent",
                                    format!("Restart {}", self.agent_label()),
                                )
                                .icon(IconName::Refresh)
                                .style(ButtonStyle::Filled)
                                .on_click(cx.listener(|this, _, _, cx| this.start_process(cx))),
                            ),
                        ),
                )
                .into_any_element(),
        )
    }

    /// "goose needs a provider": the agent's own terminal flow, then a
    /// reconnect. Nothing runs behind the user's back.
    fn render_auth_banner(&self, auth: &AuthPrompt, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let mut buttons = h_flex().gap(px(8.));
        if let Some(command) = &auth.command {
            let command = command.clone();
            buttons = buttons.child(
                Button::new("authenticate-agent", "Authenticate")
                    .icon(IconName::Terminal)
                    .style(ButtonStyle::Filled)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(ChatEvent::Authenticate {
                            command: command.clone(),
                        });
                    })),
            );
        }
        buttons = buttons.child(
            Button::new("reconnect-agent", "Reconnect")
                .icon(IconName::Refresh)
                .style(ButtonStyle::Outlined)
                .on_click(cx.listener(|this, _, _, cx| this.start_process(cx))),
        );
        h_flex()
            .items_start()
            .gap(px(8.))
            .mx(px(16.))
            .mt(px(12.))
            .px(px(12.))
            .py(px(10.))
            .rounded(px(6.))
            .border_1()
            .border_color(colors.warning.opacity(0.4))
            .bg(colors.warning_background)
            .child(
                div()
                    .pt(px(2.))
                    .child(Icon::new(IconName::Warning).color(Color::Warning)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .gap(px(6.))
                    .child(
                        Label::new(format!("{} needs a provider", self.agent_label()))
                            .weight(FontWeight::MEDIUM),
                    )
                    .child(
                        Label::new(auth.message.clone())
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .when_some(auth.description.clone(), |this, description| {
                        this.child(
                            Label::new(description)
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                    })
                    .when_some(auth.command.clone(), |this, command| {
                        this.child(
                            Label::new(format!(
                                "Run `{command}` in the terminal, then reconnect."
                            ))
                            .size(LabelSize::Small),
                        )
                    })
                    .when(auth.command.is_none(), |this| {
                        this.child(
                            Label::new(
                                "The agent advertised no terminal command. Configure it in its own settings, then reconnect.",
                            )
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                        )
                    })
                    .child(buttons),
            )
            .into_any_element()
    }

    pub(super) fn render_row(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(row) = self.transcript.rows.get(index) else {
            return div().into_any_element();
        };
        // Verbosity: "essentials" keeps the conversation and hides the steps
        // that worked, leaving failures and the agent's own cards in place.
        let essentials = crate::settings::Settings::get(cx).verbosity == "essentials";
        let is_card = matches!(
            row,
            Row::Tool { name, .. }
                if name == "propose_plan" || name == "pi_gpui_subagent" || name == "subagent"
        );
        let worked = matches!(row, Row::Tool { status, .. } if *status != ToolStatus::Failed);
        let pinned_tool = matches!(row, Row::Tool { name, status, .. } if name == "todo_write" && *status != ToolStatus::Failed);
        if pinned_tool || (essentials && worked && !is_card) {
            return div().into_any_element();
        }
        let colors = cx.theme().colors.clone();
        let answer = match row {
            Row::Assistant { text, .. } if !text.is_empty() => {
                let hash = text_hash(text);
                let entry = self
                    .markdown_cache
                    .entry(index)
                    .or_insert_with(|| (hash, markdown::parse(text).into()));
                if entry.0 != hash {
                    *entry = (hash, markdown::parse(text).into());
                }
                Some(entry.1.clone())
            }
            _ => None,
        };

        let default_open = details_expanded(cx);
        let key = |part: &str| SharedString::from(format!("{index}:{part}"));

        // The agent's own tools are drawn as cards instead of a tool line.
        let card_tool = matches!(row, Row::Tool { name, .. } if name == "propose_plan" || name == "pi_gpui_subagent" || name == "subagent");
        let agent_card = if card_tool {
            self.render_agent_card(index, window, cx)
        } else {
            None
        };

        let content = match row {
            Row::User {
                text,
                steering,
                images,
                ..
            } => v_flex()
                .gap(px(4.))
                .when(*steering, |this| {
                    this.child(
                        h_flex()
                            .gap(px(4.))
                            .child(
                                Icon::new(IconName::ArrowUp)
                                    .size(IconSize::XSmall)
                                    .color(Color::Accent),
                            )
                            .child(
                                Label::new("Steering message")
                                    .size(LabelSize::XSmall)
                                    .color(Color::Accent),
                            ),
                    )
                })
                .child(
                    // A filled block with its own outline: tool rows are outlined
                    // cards on the panel background, so a message of yours reads
                    // as a quote rather than as another run.
                    div()
                        .px(px(12.))
                        .py(px(8.))
                        .rounded(px(8.))
                        .border_2()
                        .border_color(colors.border)
                        .bg({
                            // A touch darker than the panel, in light and dark themes alike.
                            let mut background = colors.element_background;
                            background.l = (background.l - 0.04).max(0.);
                            background
                        })
                        .child(SelectableText::new(
                            key("user"),
                            attachments::display_text(text),
                            &self.selection,
                        )),
                )
                .when(!images.is_empty(), |this| {
                    this.child(thumbnails(index, images, &colors))
                })
                .into_any_element(),
            Row::Assistant {
                text,
                thinking,
                streaming,
                error,
                thought_overrides,
                ..
            } => {
                let thoughts = split_thoughts(thinking);
                if text.is_empty() && thoughts.is_empty() && error.is_none() {
                    // Nothing to show yet; the activity line says what pi is doing.
                    return div().into_any_element();
                }
                let thinking_live = *streaming && text.is_empty();
                v_flex()
                    .gap(px(8.))
                    .when(!thoughts.is_empty(), |this| {
                        this.child(self.render_thoughts(
                            index,
                            &thoughts,
                            thought_overrides,
                            default_open,
                            thinking_live,
                            cx,
                        ))
                    })
                    .when_some(answer, |this, blocks| {
                        this.child(markdown::render(
                            &format!("{index}:md"),
                            &blocks,
                            &self.selection,
                            window,
                            cx,
                        ))
                    })
                    .when_some(error.clone(), |this, error| {
                        this.child(
                            h_flex()
                                .items_start()
                                .gap(px(6.))
                                .px(px(10.))
                                .py(px(6.))
                                .rounded(px(6.))
                                .bg(colors.error_background)
                                .child(
                                    div().pt(px(2.)).child(
                                        Icon::new(IconName::Warning)
                                            .size(IconSize::XSmall)
                                            .color(Color::Error),
                                    ),
                                )
                                .child(
                                    SelectableText::new(key("error"), error, &self.selection)
                                        .size(LabelSize::Small),
                                ),
                        )
                    })
                    .into_any_element()
            }
            Row::Tool {
                name,
                detail,
                status,
                output,
                images,
                expanded,
                view,
                log,
                links,
                ..
            } => {
                let session_links = self.render_session_links(index, links, cx);
                let plugin_view = view
                    .as_ref()
                    .map(|call_id| self.render_plugin_view(call_id, name, cx));
                let plugin_prompt = self.render_plugin_prompt(index, window, cx);
                let has_details = !output.is_empty() || !images.is_empty();
                let running = *status == ToolStatus::Running;
                // Output streams in open, unless the user closed this row.
                let open = expanded.unwrap_or(default_open || (running && !output.is_empty()))
                    && has_details;
                let timing = match (running, log.started, log.duration_ms) {
                    (true, Some(started), _) => Some(format!("{} s", started.elapsed().as_secs())),
                    (false, _, Some(ms)) => Some(format_duration(ms)),
                    _ => None,
                };
                let log_button =
                    (!log.text.is_empty() || log.file.is_some()).then(|| {
                        IconButton::new(("tool-log", index), IconName::Terminal)
                            .size(ButtonSize::Compact)
                            .icon_size(IconSize::XSmall)
                            .tooltip(Tooltip::text(if running { "Live log" } else { "Full log" }))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_log(index, window, cx)
                            }))
                    });
                let status_icon = match status {
                    ToolStatus::Running => Spinner::new()
                        .size(IconSize::XSmall)
                        .color(Color::Accent)
                        .into_any_element(),
                    ToolStatus::Done => Icon::new(IconName::Check)
                        .size(IconSize::XSmall)
                        .color(Color::Success)
                        .into_any_element(),
                    ToolStatus::Failed => Icon::new(IconName::Close)
                        .size(IconSize::XSmall)
                        .color(Color::Error)
                        .into_any_element(),
                };
                v_flex()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(colors.border_variant)
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .h(px(28.))
                            .pl(px(8.))
                            .pr(px(4.))
                            .bg(colors.panel_background)
                            .child(status_icon)
                            .child(
                                Icon::new(tool_icon(name))
                                    .size(IconSize::XSmall)
                                    .color(Color::Muted),
                            )
                            .child(
                                Label::new(name.clone())
                                    .size(LabelSize::Small)
                                    .weight(FontWeight::MEDIUM),
                            )
                            .child(
                                div().flex_1().min_w(px(0.)).child(
                                    Label::new(attachments::display_text(detail))
                                        .size(LabelSize::Small)
                                        .color(Color::Muted)
                                        .monospace()
                                        .truncate(),
                                ),
                            )
                            .when_some(timing, |this, timing| {
                                this.child(
                                    Label::new(timing)
                                        .size(LabelSize::XSmall)
                                        .color(Color::Placeholder),
                                )
                            })
                            .children(log_button)
                            .when(has_details, |this| {
                                this.child(disclosure_button(
                                    ("tool-disclosure", index),
                                    open,
                                    "output",
                                    cx.listener(move |this, _, _, cx| this.toggle_tool(index, cx)),
                                ))
                            }),
                    )
                    .when(open, |this| {
                        this.child(
                            div()
                                .px(px(8.))
                                .py(px(6.))
                                .border_t_1()
                                .border_color(colors.border_variant)
                                .child(
                                    SelectableText::new(
                                        key("output"),
                                        SharedString::from(output.clone()),
                                        &self.selection,
                                    )
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted)
                                    .monospace(),
                                )
                                .when(!images.is_empty(), |this| {
                                    this.child(
                                        div().pt(px(6.)).child(thumbnails(index, images, &colors)),
                                    )
                                }),
                        )
                    })
                    .children(session_links)
                    .children(plugin_prompt)
                    .children(plugin_view)
                    .into_any_element()
            }
            Row::Summary {
                kind,
                state,
                summary,
                tokens_before,
                tokens_after,
                expanded,
            } => {
                let headline = match (kind, state) {
                    (SummaryKind::Branch, _) => "Summary of the branch you left".to_string(),
                    (_, SummaryState::Running) => "Compacting context…".to_string(),
                    (_, SummaryState::Done) => "Context compacted".to_string(),
                    (_, SummaryState::Aborted) => "Compaction stopped".to_string(),
                    (_, SummaryState::Failed(error)) => {
                        let reason = error.strip_prefix("Compaction failed: ").unwrap_or(error);
                        format!("Compaction failed: {reason}")
                    }
                };
                let detail = match (tokens_before, tokens_after) {
                    (Some(before), Some(after)) => {
                        format!(
                            "{} → {} tokens",
                            format_tokens(*before),
                            format_tokens(*after)
                        )
                    }
                    (Some(before), None) => format!("from {} tokens", format_tokens(*before)),
                    _ => String::new(),
                };
                let icon = match state {
                    SummaryState::Running => Spinner::new()
                        .size(IconSize::XSmall)
                        .color(Color::Accent)
                        .into_any_element(),
                    SummaryState::Failed(_) => Icon::new(IconName::Warning)
                        .size(IconSize::XSmall)
                        .color(Color::Error)
                        .into_any_element(),
                    _ => Icon::new(IconName::Archive)
                        .size(IconSize::XSmall)
                        .color(Color::Muted)
                        .into_any_element(),
                };
                let has_summary = !summary.is_empty();
                let open = *expanded && has_summary;
                let body = open.then(|| {
                    let nodes = markdown::parse(summary);
                    div()
                        .px(px(14.))
                        .py(px(10.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(colors.border_variant)
                        .bg(colors.elevated_surface_background)
                        .child(markdown::render(
                            &format!("{index}:summary"),
                            &nodes,
                            &self.selection,
                            window,
                            cx,
                        ))
                });
                let rule = || div().flex_1().h(px(1.)).bg(colors.border_variant);
                v_flex()
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .gap(px(10.))
                            .child(rule())
                            .child(
                                h_flex()
                                    .gap(px(6.))
                                    .flex_none()
                                    .child(icon)
                                    .child(Label::new(headline).size(LabelSize::Small).color(
                                        match state {
                                            SummaryState::Failed(_) => Color::Error,
                                            _ => Color::Muted,
                                        },
                                    ))
                                    .when(!detail.is_empty(), |this| {
                                        this.child(
                                            Label::new(detail)
                                                .size(LabelSize::XSmall)
                                                .color(Color::Placeholder),
                                        )
                                    })
                                    .when(has_summary, |this| {
                                        this.child(disclosure_button(
                                            ("summary-disclosure", index),
                                            open,
                                            "summary",
                                            cx.listener(move |this, _, _, cx| {
                                                this.toggle_summary(index, cx)
                                            }),
                                        ))
                                    }),
                            )
                            .child(rule()),
                    )
                    .children(body)
                    .into_any_element()
            }
            Row::Dialog(dialog) => self.render_dialog(index, dialog, cx),
            Row::Notice { tone, text } => {
                let (icon, color) = match tone {
                    Tone::Info => (IconName::Info, Color::Muted),
                    Tone::Warning => (IconName::Warning, Color::Warning),
                    Tone::Error => (IconName::Warning, Color::Error),
                };
                let undo_here = self
                    .restore_undo
                    .as_ref()
                    .is_some_and(|(row, _)| *row == index);
                h_flex()
                    .items_start()
                    .gap(px(6.))
                    .child(
                        div()
                            .pt(px(2.))
                            .child(Icon::new(icon).size(IconSize::XSmall).color(color)),
                    )
                    .child(
                        SelectableText::new(
                            key("notice"),
                            SharedString::from(text.clone()),
                            &self.selection,
                        )
                        .size(LabelSize::Small)
                        .color(color),
                    )
                    .when(undo_here, |this| {
                        this.child(
                            Button::new(("undo-restore", index), "Undo restore")
                                .size(ButtonSize::Compact)
                                .on_click(cx.listener(|this, _, _, cx| this.undo_restore(cx))),
                        )
                    })
                    .into_any_element()
            }
        };
        let content = agent_card.unwrap_or(content);

        let forkable = !matches!(
            row,
            Row::Notice { .. } | Row::Summary { .. } | Row::Dialog(_)
        ) && self.can_fork();
        let sent_at = match row {
            Row::User { at, .. } | Row::Assistant { at, .. } => *at,
            _ => None,
        };
        let fork_tooltip = if matches!(row, Row::User { .. }) {
            "Fork from this message"
        } else {
            "Fork after this turn"
        };
        // Only where a fork is possible: both need pi idle.
        let jump = self.jump_kind(index).filter(|_| forkable);
        div()
            .id(("row", index))
            .group(ROW_GROUP)
            .w_full()
            .flex()
            .justify_center()
            .px(px(ROW_GUTTER))
            .py(px(6.))
            .child(
                div()
                    .relative()
                    .w_full()
                    .child(content)
                    .when_some(sent_at, |this, at| {
                        // A small pill on the row's top edge, like a chat app's
                        // hover toolbar; the full date is in its tooltip.
                        this.child(
                            div()
                                .id(("time", index))
                                .absolute()
                                .top(px(-9.))
                                .right(px(8.))
                                .px(px(6.))
                                .rounded(px(5.))
                                .border_1()
                                .border_color(colors.border_variant)
                                .bg(colors.editor_background)
                                .opacity(0.)
                                .group_hover(ROW_GROUP, |style| style.opacity(1.))
                                .tooltip(Tooltip::text(format_time(at, true)))
                                .child(
                                    Label::new(format_time(at, false))
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                ),
                        )
                    })
                    .when(forkable || self.saved_checkpoint(index).is_some(), |this| {
                        // In the row's left gutter, which is part of the row's
                        // hover area, so the buttons stay while the pointer moves to them.
                        this.child(
                            h_flex()
                                .absolute()
                                .top(px(0.))
                                .left(px(-(ROW_GUTTER - 2.)))
                                .gap(px(1.))
                                .opacity(0.)
                                .group_hover(ROW_GROUP, |style| style.opacity(1.))
                                .when(self.saved_checkpoint(index).is_some(), |this| {
                                    this.child(
                                        IconButton::new(
                                            ("restore-files", index),
                                            IconName::Restore,
                                        )
                                        .size(ButtonSize::Compact)
                                        .icon_size(IconSize::XSmall)
                                        .tooltip(Tooltip::text(
                                            "Restore files to before this message",
                                        ))
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.confirm_restore(index, window, cx)
                                            }),
                                        ),
                                    )
                                })
                                .when(forkable, |this| {
                                    this.child(
                                        IconButton::new(("fork", index), IconName::Fork)
                                            .size(ButtonSize::Compact)
                                            .icon_size(IconSize::XSmall)
                                            .tooltip(Tooltip::text(fork_tooltip))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.fork_from_row(index, cx)
                                            })),
                                    )
                                })
                                .when_some(jump, |this, kind| {
                                    this.child(
                                        IconButton::new(("jump", index), IconName::Rewind)
                                            .size(ButtonSize::Compact)
                                            .icon_size(IconSize::XSmall)
                                            .tooltip(Tooltip::text(
                                                if kind == tree::NodeKind::User {
                                                    "Go back and edit this message"
                                                } else {
                                                    "Go back to this answer"
                                                },
                                            ))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.jump_to_row(index, cx)
                                            })),
                                    )
                                }),
                        )
                    }),
            )
            .into_any_element()
    }

    /// One line per thought with a disclosure button on the right; an open
    /// thought shows its full text once (the preview is not repeated).
    pub(super) fn render_thoughts(
        &self,
        row: usize,
        thoughts: &[Thought],
        overrides: &BTreeMap<usize, bool>,
        default_open: bool,
        thinking_live: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let last = thoughts.len() - 1;
        let items = thoughts.iter().enumerate().map(|(position, thought)| {
            let expandable = thought.is_expandable();
            let open = expandable && overrides.get(&position).copied().unwrap_or(default_open);
            let live = thinking_live && position == last;

            let content = if open {
                v_flex()
                    .gap(px(2.))
                    .when_some(thought.title.clone(), |this, title| {
                        this.child(
                            Label::new(title)
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .weight(FontWeight::MEDIUM),
                        )
                    })
                    .child(
                        SelectableText::new(
                            format!("{row}:thought:{position}"),
                            SharedString::from(thought.body.clone()),
                            &self.selection,
                        )
                        .size(LabelSize::Small)
                        .color(Color::Placeholder)
                        .italic(),
                    )
                    .into_any_element()
            } else if live {
                LoadingLabel::new(thought.preview())
                    .size(LabelSize::Small)
                    .into_any_element()
            } else {
                Label::new(thought.preview())
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .italic()
                    .truncate()
                    .into_any_element()
            };

            h_flex()
                .items_start()
                .gap(px(4.))
                .child(div().flex_1().min_w(px(0.)).py(px(2.)).child(content))
                .when(expandable, |this| {
                    this.child(disclosure_button(
                        ("thought-disclosure", position),
                        open,
                        "thought",
                        cx.listener(move |this, _, _, cx| this.toggle_thought(row, position, cx)),
                    ))
                })
        });

        v_flex()
            .gap(px(2.))
            .pl(px(10.))
            .border_l_1()
            .border_color(colors.border_variant)
            .children(items)
            .into_any_element()
    }

    pub(super) fn render_model_picker(
        &self,
        picker: &ModelPicker,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let models = self.filtered_models(cx);
        let highlighted = picker.highlighted.min(models.len().saturating_sub(1));

        let mut rows: Vec<AnyElement> = Vec::new();
        let mut highlighted_child = 0;
        let mut provider: Option<SharedString> = None;
        for (index, model) in models.iter().enumerate() {
            if provider.as_ref() != Some(&model.provider) {
                provider = Some(model.provider.clone());
                rows.push(
                    div()
                        .px(px(8.))
                        .pt(px(if index == 0 { 2. } else { 8. }))
                        .pb(px(2.))
                        .child(
                            Label::new(model.provider.to_uppercase())
                                .size(LabelSize::XSmall)
                                .color(Color::Placeholder),
                        )
                        .into_any_element(),
                );
            }
            if index == highlighted {
                highlighted_child = rows.len();
            }
            let is_current = self.model.as_ref().is_some_and(|current| {
                current.provider == model.provider && current.id == model.id
            });
            let selected = model.clone();
            rows.push(
                ListItem::new(ElementId::Name(
                    format!("model:{}/{}", model.provider, model.id).into(),
                ))
                .toggle_state(index == highlighted)
                .start_slot(
                    div()
                        .w(px(14.))
                        .flex()
                        .justify_center()
                        .when(is_current, |this| {
                            this.child(
                                Icon::new(IconName::Check)
                                    .size(IconSize::XSmall)
                                    .color(Color::Accent),
                            )
                        }),
                )
                .child(
                    Label::new(model.name.clone())
                        .size(LabelSize::Small)
                        .truncate(),
                )
                .when_some(model.context_window.map(format_tokens), |this, context| {
                    this.end_slot(
                        Label::new(context)
                            .size(LabelSize::XSmall)
                            .color(Color::Placeholder),
                    )
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.select_model(selected.clone(), window, cx)
                }))
                .into_any_element(),
            );
        }
        if picker.scroll_to_highlight {
            picker.scroll.scroll_to_item(highlighted_child);
        }

        let body = if self.available_models.is_none() {
            h_flex()
                .gap(px(6.))
                .px(px(10.))
                .py(px(10.))
                .child(Spinner::new().size(IconSize::XSmall))
                .child(LoadingLabel::new("Loading models…").size(LabelSize::Small))
                .into_any_element()
        } else if rows.is_empty() {
            div()
                .px(px(10.))
                .py(px(10.))
                .child(
                    Label::new("No models match")
                        .size(LabelSize::Small)
                        .color(Color::Placeholder),
                )
                .into_any_element()
        } else {
            div()
                .id("model-list")
                .max_h(px(300.))
                .overflow_y_scroll()
                .track_scroll(&picker.scroll)
                .p(px(4.))
                .children(rows)
                .into_any_element()
        };

        let current_level = self.thinking_level.clone().unwrap_or_default();
        let show_thinking = self.capabilities.thinking_level && self.thinking_levels.len() > 1;
        v_flex()
            .id("model-picker")
            .key_context(MODEL_PICKER_CONTEXT)
            .w(px(380.))
            .mb(px(6.))
            .rounded(px(8.))
            .border_1()
            .border_color(colors.border)
            .bg(colors.elevated_surface_background)
            .shadow_lg()
            .occlude()
            .on_action(cx.listener(Self::confirm_model))
            .on_action(cx.listener(Self::dismiss_model_picker))
            .on_action(
                cx.listener(|this, _: &text_input::Up, _, cx| this.move_model_highlight(-1, cx)),
            )
            .on_action(
                cx.listener(|this, _: &text_input::Down, _, cx| this.move_model_highlight(1, cx)),
            )
            .on_mouse_down_out(
                cx.listener(|this, _, window, cx| this.close_model_picker(window, cx)),
            )
            .child(
                div()
                    .border_b_1()
                    .border_color(colors.border_variant)
                    .child(picker.filter.clone()),
            )
            .child(body)
            .when(show_thinking, |this| {
                this.child(
                    h_flex()
                        .flex_wrap()
                        .gap(px(4.))
                        .px(px(8.))
                        .py(px(6.))
                        .border_t_1()
                        .border_color(colors.border_variant)
                        .child(
                            div().mr(px(4.)).child(
                                Label::new("Thinking")
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            ),
                        )
                        .children(self.thinking_levels.iter().enumerate().map(
                            |(position, level)| {
                                let level = level.clone();
                                Button::new(("thinking-level", position), level.clone())
                                    .size(ButtonSize::Compact)
                                    .toggle_state(current_level == level.as_ref())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.select_thinking_level(level.clone(), cx)
                                    }))
                            },
                        )),
                )
            })
            .into_any_element()
    }

    pub(super) fn render_model_chip(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let open = self.model_picker.is_some();
        let chip = h_flex()
            .id("model-chip")
            .gap(px(4.))
            .h(px(22.))
            .px(px(6.))
            .min_w(px(0.))
            .rounded(px(5.))
            .cursor_pointer()
            .when(open, |this| this.bg(colors.ghost_element_selected))
            .hover(|style| style.bg(colors.ghost_element_hover))
            .active(|style| style.bg(colors.ghost_element_active))
            // Keep focus in the composer; the picker focuses its own filter.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_model_picker(&ToggleModelPicker, window, cx)
            }))
            .tooltip(Tooltip::with_keys("Change model", "⌘⇧M"))
            .when(self.switching_model, |this| {
                this.child(Spinner::new().size(IconSize::XSmall).color(Color::Accent))
            })
            .child(
                Label::new(self.model_label())
                    .size(LabelSize::XSmall)
                    .color(Color::Muted)
                    .truncate(),
            )
            .child(
                Icon::new(IconName::ChevronDown)
                    .size(IconSize::XSmall)
                    .color(Color::Placeholder),
            );

        let picker = self
            .model_picker
            .as_ref()
            .map(|picker| self.render_model_picker(picker, cx));
        div()
            .relative()
            .flex()
            .min_w(px(0.))
            .child(chip)
            .when_some(picker, |this, picker| {
                // Anchored at the chip's top-left corner, opening upwards.
                this.child(
                    div().absolute().top_0().left_0().child(
                        deferred(
                            anchored()
                                .anchor(Anchor::BottomLeft)
                                .snap_to_window_with_margin(px(8.))
                                .child(picker),
                        )
                        .with_priority(1),
                    ),
                )
            })
            .into_any_element()
    }

    /// Messages waiting for the run to end, above the composer.
    /// Runs of pi-subagents still working: their id and their status folder.
    pub(super) fn external_runs_to_watch(&self) -> Vec<(String, PathBuf)> {
        let mut watched = Vec::new();
        for row in &self.transcript.rows {
            let Row::Tool { name, details, .. } = row else {
                continue;
            };
            if name != "subagent" {
                continue;
            }
            let Some((id, dir)) = agent::external_run(details) else {
                continue;
            };
            let finished = self.external_runs.get(&id).is_some_and(|runs| {
                !runs.is_empty() && runs.iter().all(|run| run.status != "running")
            });
            if !finished {
                watched.push((id, dir));
            }
        }
        watched
    }

    /// Reads those runs' own status once a second until none is running, so
    /// the card's circle stops (and turns into a check or a cross) when the
    /// background work is over.
    pub(super) fn ensure_external_runs_watched(&mut self, cx: &mut Context<Self>) {
        if self.external_polling || self.external_runs_to_watch().is_empty() {
            return;
        }
        self.external_polling = true;
        self._external_task = cx.spawn(async move |this, cx| {
            loop {
                let watched = this
                    .update(cx, |this, _| this.external_runs_to_watch())
                    .unwrap_or_default();
                if watched.is_empty() {
                    break;
                }
                let read = cx
                    .background_spawn(async move {
                        let mut found = Vec::new();
                        for (id, dir) in watched {
                            let Ok(text) = std::fs::read_to_string(dir.join("status.json")) else {
                                continue;
                            };
                            let Ok(status) = serde_json::from_str::<serde_json::Value>(&text)
                            else {
                                continue;
                            };
                            let runs = agent::live_runs(&status);
                            if !runs.is_empty() {
                                found.push((id, runs));
                            }
                        }
                        found
                    })
                    .await;
                if this
                    .update(cx, |this, cx| {
                        for (id, runs) in read {
                            this.external_runs.insert(id, runs);
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(1))
                    .await;
            }
            this.update(cx, |this, cx| {
                this.external_polling = false;
                cx.notify();
            })
            .ok();
        });
    }

    /// Diff comments waiting for the next message, as removable chips.
    pub(super) fn render_review_comments(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.review_comments.is_empty() {
            return None;
        }
        let colors = cx.theme().colors.clone();
        let chips = self
            .review_comments
            .iter()
            .enumerate()
            .map(|(index, comment)| {
                let file = comment.path.rsplit('/').next().unwrap_or(&comment.path);
                let text = format!("{file}:{} · {}", comment.line, comment.comment);
                h_flex()
                    .h(px(26.))
                    .max_w(px(300.))
                    .pl(px(8.))
                    .pr(px(2.))
                    .gap(px(6.))
                    .rounded(px(6.))
                    .bg(colors.elevated_surface_background)
                    .child(
                        Icon::new(IconName::Message)
                            .size(IconSize::XSmall)
                            .color(Color::Accent),
                    )
                    .child(
                        div()
                            .min_w(px(0.))
                            .child(Label::new(text).size(LabelSize::Small).truncate()),
                    )
                    .child(
                        IconButton::new(("review-comment-remove", index), IconName::Close)
                            .size(ButtonSize::Compact)
                            .icon_size(IconSize::XSmall)
                            .tooltip(Tooltip::text("Remove"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if index < this.review_comments.len() {
                                    this.review_comments.remove(index);
                                    cx.notify();
                                }
                            })),
                    )
            });
        Some(
            h_flex()
                .flex_wrap()
                .gap(px(4.))
                .children(chips)
                .into_any_element(),
        )
    }

    pub(super) fn render_queue(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.queued.is_empty() {
            return None;
        }
        let colors = cx.theme().colors.clone();
        let rows = self.queued.iter().enumerate().map(|(index, text)| {
            let text = attachments::display_text(text);
            h_flex()
                .h(px(30.))
                .pl(px(30.))
                .pr(px(2.))
                .gap(px(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .child(Label::new(text).size(LabelSize::Small).truncate()),
                )
                .child(
                    IconButton::new(("queued-steer", index), IconName::ArrowUp)
                        .size(ButtonSize::Compact)
                        .icon_size(IconSize::XSmall)
                        .tooltip(Tooltip::text("Steer now"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if index < this.queued.len() {
                                let text = this.queued.remove(index);
                                this.send_prompt(&text, true, cx);
                                cx.notify();
                            }
                        })),
                )
                .child(
                    IconButton::new(("queued-edit", index), IconName::Pencil)
                        .size(ButtonSize::Compact)
                        .icon_size(IconSize::XSmall)
                        .tooltip(Tooltip::text("Edit"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if index < this.queued.len() {
                                let text = this.queued.remove(index);
                                let draft = this.composer.read(cx).text().trim().to_string();
                                let text = if draft.is_empty() {
                                    text
                                } else {
                                    format!("{text}\n\n{draft}")
                                };
                                this.composer
                                    .update(cx, |composer, cx| composer.set_text(text, cx));
                                window.focus(&this.composer.read(cx).focus_handle(cx), cx);
                                cx.notify();
                            }
                        })),
                )
                .child(
                    IconButton::new(("queued-remove", index), IconName::Close)
                        .size(ButtonSize::Compact)
                        .icon_size(IconSize::XSmall)
                        .tooltip(Tooltip::text("Remove"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if index < this.queued.len() {
                                this.queued.remove(index);
                                cx.notify();
                            }
                        })),
                )
        });
        Some(
            v_flex()
                .w_full()
                .px(px(6.))
                .py(px(4.))
                .rounded(px(8.))
                .border_1()
                .border_color(colors.border_variant)
                .bg(colors.elevated_surface_background)
                .child(
                    h_flex()
                        .gap(px(8.))
                        .px(px(8.))
                        .pt(px(4.))
                        .pb(px(2.))
                        .child(
                            Icon::new(IconName::ListTree)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                        .child(
                            Label::new(format!("Queued · {}", self.queued.len()))
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                )
                .children(rows)
                .into_any_element(),
        )
    }

    pub(super) fn render_composer(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = cx.theme().colors.clone();
        let ready = matches!(self.connection, Connection::Ready(_));
        let composer_focus = self.composer.read(cx).focus_handle(cx);
        let focused = composer_focus.is_focused(window);
        let slash_matches = self.slash_matches(cx);
        let slash_menu =
            (!slash_matches.is_empty()).then(|| self.render_slash_menu(&slash_matches, cx));
        let mention_menu = self
            .mention_matches(cx)
            .map(|(_, matches)| self.render_mention_menu(&matches, cx));
        let has_text = !self.composer.read(cx).text().trim().is_empty();

        // Fixed height, so the list does not jump when activity appears.
        let activity_line = h_flex()
            .h(px(22.))
            .gap(px(6.))
            .when_some(self.activity(), |this, activity| {
                this.child(Spinner::new().size(IconSize::XSmall).color(Color::Accent))
                    .child(LoadingLabel::new(activity).size(LabelSize::Small))
            })
            .when(self.transcript.running, |this| {
                this.child(div().flex_1()).child(
                    h_flex()
                        .gap(px(4.))
                        .child(
                            Label::new("to stop")
                                .size(LabelSize::XSmall)
                                .color(Color::Placeholder),
                        )
                        .child(KeyHint::new("Esc")),
                )
            });

        let send_tooltip = if self.transcript.running {
            "Steer the run"
        } else {
            "Send"
        };
        let plugin_buttons: Vec<AnyElement> = {
            let registry = self.plugins.read(cx);
            registry
                .composer_commands()
                .map(|command| {
                    let active = registry.is_command_active(&command.id);
                    let tooltip = Tooltip::with_optional_keys(
                        command.title.clone(),
                        command
                            .keybinding
                            .as_deref()
                            .map(|keys| plugins::display_keys(keys).into()),
                    );
                    let command_id = command.id.clone();
                    IconButton::new(
                        ElementId::Name(format!("plugin-command:{}", command.id).into()),
                        command.icon,
                    )
                    .size(ButtonSize::Medium)
                    .when(active, |this| {
                        this.style(ButtonStyle::Tinted(TintColor::Error))
                    })
                    .tooltip(tooltip)
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.run_plugin_command(&command_id, cx)),
                    )
                    .into_any_element()
                })
                .collect()
        };

        let actions = h_flex()
            .gap(px(4.))
            .when(self.capabilities.plugins, |this| {
                this.children(plugin_buttons)
            })
            .when(self.transcript.running, |this| {
                this.child(
                    IconButton::new("stop-run", IconName::Stop)
                        .style(ButtonStyle::Tinted(TintColor::Error))
                        .size(ButtonSize::Medium)
                        .icon_size(IconSize::XSmall)
                        .tooltip(Tooltip::with_keys("Stop", "Esc"))
                        .on_click(cx.listener(|this, _, _, cx| this.request_abort(cx))),
                )
            })
            .child(
                IconButton::new("send", IconName::ArrowUp)
                    .style(if has_text && ready {
                        ButtonStyle::Tinted(TintColor::Accent)
                    } else {
                        ButtonStyle::Filled
                    })
                    .size(ButtonSize::Medium)
                    .disabled(!has_text || !ready)
                    .loading(self.transcript.pending_prompt && !self.transcript.running)
                    .tooltip(Tooltip::with_keys(send_tooltip, "Enter"))
                    .on_click(cx.listener(|this, _, window, cx| this.submit(&Submit, window, cx))),
            );

        div()
            .flex_none()
            .w_full()
            .flex()
            .justify_center()
            .px(px(20.))
            .pt(px(2.))
            .pb(px(14.))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(6.))
                    .child(activity_line)
                    .children(self.render_pinned(cx))
                    .children(self.render_queue(cx))
                    .children(self.render_subagents_pill(cx))
                    .children(self.render_review_comments(cx))
                    .child(
                        v_flex()
                            .relative()
                            .when(slash_menu.is_some(), |this| this.key_context(SLASH_CONTEXT))
                            // Files dropped from Finder become chips, like pasted ones.
                            .drag_over::<gpui::ExternalPaths>({
                                let border = colors.text_accent;
                                move |style, _, _, _| style.border_color(border)
                            })
                            .drag_over::<DraggedFile>({
                                let border = colors.text_accent;
                                move |style, _, _, _| style.border_color(border)
                            })
                            .children(slash_menu)
                            .children(mention_menu)
                            .w_full()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(if focused {
                                colors.border_focused
                            } else {
                                colors.border
                            })
                            .bg(colors.panel_background)
                            .when(!ready, |this| this.opacity(0.6))
                            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                window.focus(&composer_focus, cx);
                                cx.stop_propagation();
                            })
                            .child(self.composer.clone())
                            .child(
                                h_flex()
                                    .gap(px(8.))
                                    .px(px(8.))
                                    .pb(px(6.))
                                    .child(
                                        h_flex()
                                            .flex_1()
                                            .min_w(px(0.))
                                            .gap(px(2.))
                                            // Permission modes and the pi
                                            // experience are pi's own.
                                            .when(!self.is_acp(), |this| {
                                                this.children(self.render_mode_switch(cx))
                                                    .child(self.render_experience_chip(cx))
                                                    .child(self.render_permission_chip(cx))
                                            })
                                            .when(self.capabilities.model_selection, |this| {
                                                this.child(self.render_model_chip(cx))
                                            })
                                            .children(self.render_usage_ring(cx))
                                            .when_some(
                                                self.render_stash_button(cx),
                                                |this, button| this.child(button),
                                            )
                                            .when(self.capabilities.compact, |this| {
                                                this.child(
                                                    IconButton::new("compact", IconName::Compact)
                                                        .icon_size(IconSize::Small)
                                                        .disabled(!self.can_compact())
                                                        .loading(self.transcript.compacting)
                                                        .tooltip(Tooltip::with_keys(
                                                            "Compact context",
                                                            "⌘⇧C",
                                                        ))
                                                        .on_click(cx.listener(
                                                            |this, _, window, cx| {
                                                                this.compact(&Compact, window, cx)
                                                            },
                                                        )),
                                                )
                                            }),
                                    )
                                    .child(actions),
                            ),
                    ),
            )
    }
}
impl Focusable for ChatView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ChatView {
    /// The transcript column: a share of the pane, centered, with a grip on each
    /// edge that drags its width (see `chat_width` in the settings).
    pub(super) fn render_width_column(
        &self,
        body: AnyElement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let grip = |left_edge: bool, cx: &mut Context<Self>| {
            let id = if left_edge {
                "chat-width-left"
            } else {
                "chat-width-right"
            };
            div()
                .id(id)
                .absolute()
                .top(px(0.))
                .bottom(px(0.))
                .w(px(6.))
                // Inside the column, not across its edge: the dock's resize
                // handle owns the border, and this one must not steal the grab.
                .when(left_edge, |this| this.left(px(0.)))
                .when(!left_edge, |this| this.right(px(0.)))
                .cursor(CursorStyle::ResizeLeftRight)
                .hover(|style| style.bg(colors.border_variant))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        let room = this.pane_width.map_or(0., f32::from);
                        let width = this.width_preview.unwrap_or_else(|| {
                            crate::settings::chat_width_px(
                                crate::settings::Settings::get(cx).chat_width,
                                room,
                            )
                        });
                        this.width_drag = Some((event.position.x, width, left_edge));
                    }),
                )
        };

        let width = self
            .width_preview
            .unwrap_or(crate::settings::Settings::get(cx).chat_width);
        let view = cx.entity();
        // A plain row, not `h_flex`: its items must stretch, so the column fills
        // the pane and the transcript gets a height of its own.
        div()
            .flex()
            .flex_row()
            .flex_1()
            .min_h(px(0.))
            .w_full()
            // The share is of the pane, and the spares beside the column split
            // what is left: the column stays centered whatever the width.
            .on_children_prepainted(move |bounds, _, cx| {
                let pane: Pixels = bounds.iter().map(|bounds| bounds.size.width).sum();
                view.update(cx, |this, _| this.pane_width = Some(pane));
            })
            // The grip only starts the drag: the pane is what the pointer stays
            // over while the column changes width under it.
            .on_mouse_move(
                cx.listener(|this, event: &MouseMoveEvent, _, cx| this.drag_width(event, cx)),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.end_width_drag(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.end_width_drag(cx)),
            )
            .child(div().flex_1())
            .child(
                v_flex()
                    .relative()
                    // The width asked for, but at least half the room it has and
                    // no more than the room itself: a panel opening beside the
                    // chat squeezes the column instead of cutting it off, and the
                    // pixels come back when the panel closes.
                    .w(px(width))
                    .min_w(gpui::relative(crate::settings::MIN_CHAT_WIDTH_SHARE))
                    .max_w(gpui::relative(1.))
                    .min_h(px(0.))
                    .child(body)
                    .child(self.render_composer(window, cx))
                    .child(grip(true, cx))
                    .child(grip(false, cx)),
            )
            .child(div().flex_1())
            .into_any_element()
    }

    pub(super) fn drag_width(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let (Some((start_x, start, left_edge)), Some(pane)) = (self.width_drag, self.pane_width)
        else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.width_drag = None;
            return;
        }
        if pane <= px(1.) {
            return;
        }
        // Both edges move with the pointer, so the width changes by twice the
        // distance the pointer travels.
        let moved = f32::from(event.position.x - start_x) * 2.;
        let width = crate::settings::chat_width_px(
            if left_edge {
                start - moved
            } else {
                start + moved
            },
            f32::from(pane),
        )
        .round();
        if self.width_preview != Some(width) {
            self.width_preview = Some(width);
            cx.notify();
        }
    }

    pub(super) fn end_width_drag(&mut self, cx: &mut Context<Self>) {
        self.width_drag = None;
        let Some(width) = self.width_preview.take() else {
            return;
        };
        if width != crate::settings::Settings::get(cx).chat_width {
            crate::settings::set(cx, "chat_width", json!(width));
        }
        cx.notify();
    }
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some((item_ix, share)) = self.reveal_within.take() {
            let list = self.list_state.clone();
            window.on_next_frame(move |window, _| {
                if let Some(bounds) = list.bounds_for_item(item_ix) {
                    let offset = (bounds.size.height * share - px(80.)).max(px(0.));
                    list.scroll_to(gpui::ListOffset {
                        item_ix,
                        offset_in_item: offset,
                    });
                    window.refresh();
                }
            });
            window.request_animation_frame();
        }
        self.ensure_external_runs_watched(cx);
        self.focus_pending_dialog(window, cx);
        self.focus_new_prompt(window, cx);
        self.sync_plugin_view_focus(window, cx);
        let colors = cx.theme().colors.clone();
        let body = if self.transcript.rows.is_empty() {
            let content = match &self.connection {
                Connection::Ready(_) if self.loading_history => v_flex()
                    .items_center()
                    .gap(px(10.))
                    .child(Spinner::new().size(IconSize::Large).color(Color::Muted))
                    .child(LoadingLabel::new("Loading session history…")),
                Connection::Ready(_) => v_flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        Icon::new(IconName::Sparkle)
                            .size(IconSize::Large)
                            .color(Color::Placeholder),
                    )
                    .child(Label::new("Ready").color(Color::Muted))
                    .child(
                        Label::new(format!(
                            "Describe a task below. Enter sends it to {}.",
                            self.agent_label()
                        ))
                        .size(LabelSize::Small)
                        .color(Color::Placeholder),
                    ),
                Connection::Failed(_) | Connection::Exited(_) | Connection::NeedsAuth(_) => {
                    v_flex()
                }
            };
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .child(content)
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_h(px(0.))
                .relative()
                .child(
                    list(
                        self.list_state.clone(),
                        cx.processor(|this, index, window, cx| this.render_row(index, window, cx)),
                    )
                    .size_full(),
                )
                .child(Scrollbar::vertical(&self.list_state))
                .when_some(self.render_stages(cx), |this, stages| this.child(stages))
                .into_any_element()
        };

        // Spinners and loading labels only move while pi is busy.
        // A subagent keeps working after pi settles: its spinner needs the tick too.
        let animating = self.transcript.running
            || self.transcript.pending_prompt
            || self.loading_history
            || self.switching_model
            || self.transcript.compacting
            || self.navigating.is_some()
            || self.forking.is_some()
            || self.subagents_running()
            || self.tree.as_ref().is_some_and(|view| view.lines.is_none());
        self.animation.set_active(animating, cx);
        // The picker scrolled to its highlight during this render's layout.
        if let Some(picker) = &mut self.model_picker {
            picker.scroll_to_highlight = false;
        }

        if let Some(view) = &mut self.tree
            && view.scroll_to_selected
        {
            view.scroll.scroll_to_item(view.selected);
            view.scroll_to_selected = false;
        }
        let tree_overlay = self.tree.as_ref().map(|view| self.render_tree(view, cx));
        let log_overlay = self.render_log_viewer(cx);
        let find_bar = self.render_find_bar(window, cx);
        let stash_menu = self.render_stash_menu(cx);
        let permission_dialog = self.render_permission_dialog(cx);

        let key_context = if self.dialog_takes_keys() {
            format!("{KEY_CONTEXT} {}", dialog::DIALOG_CONTEXT)
        } else {
            KEY_CONTEXT.to_string()
        };
        v_flex()
            .relative()
            .key_context(key_context.as_str())
            .track_focus(&self.focus_handle)
            // A file from Finder or from the Files panel lands wherever the
            // chat is, not only on the composer.
            .on_drop(
                cx.listener(|this, paths: &gpui::ExternalPaths, window, cx| {
                    this.attach_files(paths.paths().to_vec(), window, cx)
                }),
            )
            .on_drop(cx.listener(|this, file: &DraggedFile, window, cx| {
                this.attach_files(vec![file.path.clone()], window, cx)
            }))
            .on_action(cx.listener(Self::dialog_up))
            .on_action(cx.listener(Self::dialog_down))
            .on_action(cx.listener(Self::dialog_confirm))
            .on_action(cx.listener(Self::dialog_cancel))
            .on_action(cx.listener(Self::release_plugin_view))
            .on_key_down(cx.listener(|this, event, window, cx| {
                // Only while the card has the keys, not while typing in the composer.
                if this.focus_handle.is_focused(window) {
                    this.dialog_key_down(event, cx);
                }
            }))
            .on_action(cx.listener(Self::toggle_tree_action))
            .on_action(cx.listener(Self::compact))
            .on_action(cx.listener(Self::tree_up))
            .on_action(cx.listener(Self::tree_down))
            .on_action(cx.listener(Self::tree_first))
            .on_action(cx.listener(Self::tree_last))
            .on_action(cx.listener(Self::tree_previous_branch))
            .on_action(cx.listener(Self::tree_next_branch))
            .on_action(cx.listener(Self::tree_go))
            .on_action(cx.listener(Self::tree_go_with_summary))
            .on_action(cx.listener(Self::tree_fork))
            .on_action(cx.listener(Self::tree_close))
            .on_action(cx.listener(Self::log_close))
            .on_action(cx.listener(Self::mention_up))
            .on_action(cx.listener(Self::mention_down))
            .on_action(cx.listener(Self::slash_up))
            .on_action(cx.listener(Self::slash_down))
            .on_action(cx.listener(Self::slash_complete))
            .on_action(cx.listener(Self::slash_dismiss))
            .on_action(cx.listener(Self::open_find))
            .on_action(cx.listener(Self::stash_draft))
            // Esc closes the stash and mention menus before it stops the run.
            .capture_action(cx.listener(|this, _: &CancelRun, _, cx| {
                if this.selection.read(cx).has_menu() {
                    this.selection
                        .update(cx, |selection, cx| selection.close_menu(cx));
                    cx.stop_propagation();
                    return;
                }
                if this.stash_open {
                    this.stash_open = false;
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                if this.mention_open {
                    this.mention_dismissed = Some(this.composer.read(cx).text());
                    this.mention_open = false;
                    this.composer
                        .update(cx, |composer, _| composer.set_vertical_passthrough(false));
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                if this.permission_menu || this.experience_menu {
                    this.close_chip_menus(cx);
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(Self::history_up))
            .on_action(cx.listener(Self::history_down))
            .on_action(cx.listener(Self::submit))
            .on_action(
                cx.listener(|this, _: &SubmitSteer, window, cx| this.submit_with(true, window, cx)),
            )
            .on_action(cx.listener(Self::cancel_run))
            .on_action(cx.listener(Self::toggle_model_picker))
            .on_action(cx.listener(Self::cycle_permission))
            .on_action(cx.listener(Self::copy_selection))
            .size_full()
            .bg(colors.editor_background)
            .text_color(colors.text)
            .text_size(px(crate::settings::Settings::get(cx).agent_text_size()))
            .line_height(px(crate::settings::Settings::get(cx).agent_line_height()))
            .children(self.render_connection_banner(cx))
            .child(self.render_width_column(body, window, cx))
            .children(tree_overlay)
            .children(log_overlay)
            .children(find_bar)
            .children(stash_menu)
            .children(permission_dialog)
            .children(self.render_selection_menu(cx))
    }
}

impl ChatView {
    /// Copy for a right click on selected text in the transcript.
    fn render_selection_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (position, text) = self.selection.read(cx).menu()?;
        let colors = cx.theme().colors.clone();
        let copy = h_flex()
            .id("selection-copy")
            .h(px(28.))
            .px(px(8.))
            .gap(px(16.))
            .rounded(px(5.))
            .cursor_pointer()
            .hover(|style| style.bg(colors.element_hover))
            .child(Label::new("Copy").size(LabelSize::Small))
            .child(div().flex_1())
            .child(
                Label::new(crate::keys::label("⌘C"))
                    .size(LabelSize::XSmall)
                    .color(Color::Placeholder),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.to_string()));
                this.selection
                    .update(cx, |selection, cx| selection.close_menu(cx));
            }));
        Some(
            deferred(
                anchored()
                    .position(position)
                    .snap_to_window_with_margin(px(8.))
                    .child(
                        v_flex()
                            .id("selection-menu")
                            .w(px(160.))
                            .p(px(4.))
                            .rounded(px(8.))
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.elevated_surface_background)
                            .shadow_lg()
                            .occlude()
                            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                this.selection
                                    .update(cx, |selection, cx| selection.close_menu(cx));
                            }))
                            .child(copy),
                    ),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }
}
