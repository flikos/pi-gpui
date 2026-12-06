//! Tool calls the agent draws as cards instead of a plain row: the plan from
//! `propose_plan` and the live runs of `subagent`.

use super::*;

/// Lines of a long plan shown before "Show full plan".
const PLAN_PREVIEW_LINES: usize = 14;

pub(super) struct Plan {
    pub title: String,
    pub markdown: String,
}

pub(super) fn plan_of(details: &Value) -> Option<Plan> {
    let plan = &details["plan"];
    let markdown = plan["markdown"]
        .as_str()
        .filter(|text| !text.trim().is_empty())?;
    Some(Plan {
        title: plan["title"]
            .as_str()
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .unwrap_or("Plan")
            .to_string(),
        markdown: markdown.trim().to_string(),
    })
}

/// A file name for a plan title: "Add dark mode!" → "add-dark-mode".
pub(super) fn plan_slug(title: &str) -> String {
    let mut slug = String::new();
    for c in title.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() >= 60 {
            break;
        }
    }
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() {
        "plan".to_string()
    } else {
        slug.to_string()
    }
}

/// The first lines of a long plan and how many are hidden; `None` when it is short.
fn plan_preview(markdown: &str) -> Option<(String, usize)> {
    let lines: Vec<&str> = markdown.lines().collect();
    (lines.len() > PLAN_PREVIEW_LINES + 4).then(|| {
        (
            lines[..PLAN_PREVIEW_LINES].join("\n"),
            lines.len() - PLAN_PREVIEW_LINES,
        )
    })
}

/// Writes the plan to `.pi-gpui/plans/<slug>.md`, next to an older plan of
/// the same name rather than over it. Returns the path.
fn save_plan(workspace: &Path, plan: &Plan) -> std::io::Result<PathBuf> {
    let directory = workspace.join(".pi-gpui").join("plans");
    std::fs::create_dir_all(&directory)?;
    let slug = plan_slug(&plan.title);
    let text = format!("# {}\n\n{}\n", plan.title, plan.markdown);
    for n in 1.. {
        let file = directory.join(if n == 1 {
            format!("{slug}.md")
        } else {
            format!("{slug}-{n}.md")
        });
        match std::fs::read_to_string(&file) {
            Ok(existing) if existing != text => continue,
            Ok(_) => return Ok(file),
            Err(_) => {
                std::fs::write(&file, &text)?;
                return Ok(file);
            }
        }
    }
    unreachable!()
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Subagent {
    pub name: String,
    pub brief: String,
    /// "running", "done" or "failed".
    pub status: String,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
    pub tokens: u64,
    pub last_tool: String,
    pub session_file: Option<PathBuf>,
}

pub(super) fn subagents_of(details: &Value) -> Vec<Subagent> {
    details["subagents"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|run| Subagent {
            name: run["name"].as_str().unwrap_or("Subagent").to_string(),
            brief: run["brief"].as_str().unwrap_or_default().to_string(),
            status: run["status"].as_str().unwrap_or("running").to_string(),
            started_at: run["startedAt"].as_i64(),
            ended_at: run["endedAt"].as_i64(),
            tokens: run["tokens"].as_u64().unwrap_or(0),
            last_tool: run["lastTool"].as_str().unwrap_or_default().to_string(),
            session_file: run["sessionFile"]
                .as_str()
                .filter(|file| !file.is_empty())
                .map(PathBuf::from),
        })
        .collect()
}

/// Runs reported by the pi-subagents plugin, which owns the `subagent` tool
/// name. Its shape differs from ours: on completion it sends
/// `details.runs` (one record per run), and while running it only has the
/// launch (`mode`, `runId`, `asyncId`, `lifecycleStatus`). Anything missing
/// stays empty and the card shows less, never nothing.
pub(super) fn external_subagents_of(details: &Value) -> Vec<Subagent> {
    let runs = details["runs"].as_array();
    if let Some(runs) = runs.filter(|runs| !runs.is_empty()) {
        return runs
            .iter()
            .map(|run| {
                let status = match run["status"].as_str().unwrap_or("running") {
                    "complete" | "completed" | "done" => "done",
                    "failed" | "stopped" | "paused" | "error" => "failed",
                    _ => "running",
                };
                Subagent {
                    name: run["agent"]
                        .as_str()
                        .or(run["sessionName"].as_str())
                        .or(run["name"].as_str())
                        .unwrap_or("Subagent")
                        .to_string(),
                    brief: run["task"].as_str().unwrap_or_default().to_string(),
                    status: status.to_string(),
                    started_at: run["startedAt"].as_i64(),
                    ended_at: run["endedAt"].as_i64(),
                    tokens: run["usage"]["totalTokens"]
                        .as_u64()
                        .or(run["tokens"].as_u64())
                        .unwrap_or(0),
                    last_tool: run["lastTool"].as_str().unwrap_or_default().to_string(),
                    session_file: run["sessionFile"]
                        .as_str()
                        .filter(|file| !file.is_empty())
                        .map(PathBuf::from),
                }
            })
            .collect();
    }
    // A launch with no results yet: one card for the run that was started.
    let present = |key: &str| !details[key].is_null();
    let running = present("asyncId") || present("asyncDir") || present("lifecycleStatus");
    if !running {
        return Vec::new();
    }
    let status = match details["lifecycleStatus"].as_str().unwrap_or("running") {
        "complete" | "completed" | "done" => "done",
        "failed" | "stopped" | "error" => "failed",
        _ => "running",
    };
    // A launch with no results yet: name the run by its shape, never by an id.
    let name = match details["mode"].as_str().unwrap_or_default() {
        "fanout" => "Parallel subagents",
        "workflow" => "Subagent workflow",
        _ => "Subagent run",
    };
    vec![Subagent {
        name: name.to_string(),
        brief: String::new(),
        status: status.to_string(),
        started_at: details["startedAt"].as_i64(),
        ended_at: details["endedAt"].as_i64(),
        tokens: 0,
        last_tool: String::new(),
        session_file: details["sessionFile"]
            .as_str()
            .filter(|file| !file.is_empty())
            .map(PathBuf::from),
    }]
}

/// The run a pi-subagents launch belongs to: its id and the folder with its
/// live `status.json`.
pub(super) fn external_run(details: &Value) -> Option<(String, PathBuf)> {
    let id = details["asyncId"]
        .as_str()
        .or(details["runId"].as_str())
        .filter(|id| !id.is_empty())?;
    let dir = details["asyncDir"].as_str().filter(|dir| !dir.is_empty())?;
    Some((id.to_string(), PathBuf::from(dir)))
}

/// One run as pi-subagents writes it in `status.json`: the truth about a
/// background run, which its tool result never updates.
pub(super) fn live_runs(status: &Value) -> Vec<Subagent> {
    let steps = status["steps"].as_array().cloned().unwrap_or_default();
    if steps.is_empty() {
        return Vec::new();
    }
    steps
        .iter()
        .map(|step| {
            let status = match step["status"].as_str().unwrap_or("running") {
                "complete" | "completed" | "done" => "done",
                "failed" | "stopped" | "paused" | "error" => "failed",
                _ => "running",
            };
            Subagent {
                name: step["agent"]
                    .as_str()
                    .or(step["sessionName"].as_str())
                    .unwrap_or("Subagent")
                    .to_string(),
                brief: step["description"]
                    .as_str()
                    .or(step["label"].as_str())
                    .unwrap_or_default()
                    .to_string(),
                status: status.to_string(),
                started_at: step["startedAt"].as_i64(),
                ended_at: step["endedAt"].as_i64(),
                tokens: step["tokens"]["total"]
                    .as_u64()
                    .or(step["tokens"].as_u64())
                    .unwrap_or(0),
                last_tool: step["currentTool"].as_str().unwrap_or_default().to_string(),
                session_file: step["sessionFile"]
                    .as_str()
                    .filter(|file| !file.is_empty())
                    .map(PathBuf::from),
            }
        })
        .collect()
}

/// The sessions of a `subagent` run, read like the links of a tool row so
/// that their cards can open them.
pub(super) fn session_files(details: &Value) -> Vec<PathBuf> {
    let external = external_subagents_of(details);
    if !external.is_empty() {
        return external
            .into_iter()
            .filter_map(|run| run.session_file)
            .collect();
    }
    subagents_of(details)
        .into_iter()
        .filter_map(|run| run.session_file)
        .collect()
}

impl ChatView {
    /// Whether any subagent card on screen still says it is running.
    pub(super) fn subagents_running(&self) -> bool {
        self.transcript.rows.iter().any(|row| match row {
            Row::Tool { name, details, .. } => {
                let runs = if name == "pi_gpui_subagent" {
                    subagents_of(details)
                } else if name == "subagent" {
                    external_run(details)
                        .and_then(|(id, _)| self.external_runs.get(&id).cloned())
                        .unwrap_or_else(|| external_subagents_of(details))
                } else {
                    return false;
                };
                runs.iter().any(|run| run.status == "running")
            }
            _ => false,
        })
    }

    /// The card a tool call is drawn as, in place of its row, when it is one
    /// of the agent's own tools.
    pub(super) fn render_agent_card(
        &self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let Some(Row::Tool {
            name,
            details,
            status,
            expanded,
            dismissed,
            ..
        }) = self.transcript.rows.get(index)
        else {
            return None;
        };
        match name.as_str() {
            "propose_plan" => {
                // "Keep planning": the row goes back to being an ordinary tool line.
                if *dismissed {
                    return None;
                }
                let plan = plan_of(details)?;
                // Actions stay until the user answers the plan or a newer one comes.
                let latest = !self.transcript.rows[index + 1..].iter().any(|row| {
                    matches!(row, Row::User { .. })
                        || matches!(row, Row::Tool { name, .. } if name == "propose_plan")
                });
                Some(self.render_plan_card(
                    index,
                    plan,
                    expanded.unwrap_or(false),
                    latest,
                    window,
                    cx,
                ))
            }
            "pi_gpui_subagent" => {
                let runs = subagents_of(details);
                (!runs.is_empty()).then(|| self.render_subagents(index, &runs, *status, false, cx))
            }
            // The pi-subagents plugin's own tool: its runs get the same cards,
            // kept live from the run's own status file while it works.
            "subagent" => {
                let live =
                    external_run(details).and_then(|(id, _)| self.external_runs.get(&id).cloned());
                let runs = match live {
                    Some(runs) if !runs.is_empty() => runs,
                    _ => external_subagents_of(details),
                };
                (!runs.is_empty()).then(|| self.render_subagents(index, &runs, *status, true, cx))
            }
            _ => None,
        }
    }

    fn render_plan_card(
        &self,
        index: usize,
        plan: Plan,
        expanded: bool,
        latest: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let preview = plan_preview(&plan.markdown);
        let shown = match (&preview, expanded) {
            (Some((head, _)), false) => head.clone(),
            _ => plan.markdown.clone(),
        };
        let nodes = markdown::parse(&shown);
        let body = markdown::render(
            &format!("{index}:plan"),
            &nodes,
            &self.selection,
            window,
            cx,
        );
        let copy_text = format!("# {}\n\n{}", plan.title, plan.markdown);
        v_flex()
            .w_full()
            .rounded(px(8.))
            .border_1()
            .border_color(colors.border_variant)
            .overflow_hidden()
            .bg(colors.panel_background)
            .child(
                h_flex()
                    .px(px(12.))
                    .pt(px(10.))
                    .pb(px(6.))
                    .gap(px(8.))
                    .child(
                        Icon::new(IconName::ListTree)
                            .size(IconSize::XSmall)
                            .color(Color::Accent),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(0.))
                            .child(
                                Label::new("Proposed plan")
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            )
                            .child(
                                div().w_full().child(
                                    Label::new(plan.title.clone())
                                        .size(LabelSize::Small)
                                        .weight(FontWeight::SEMIBOLD)
                                        .truncate(),
                                ),
                            ),
                    )
                    .child(
                        IconButton::new(("plan-copy", index), IconName::Copy)
                            .size(ButtonSize::Compact)
                            .icon_size(IconSize::XSmall)
                            .tooltip(Tooltip::text("Copy plan"))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    copy_text.clone(),
                                ));
                            })),
                    )
                    .child(
                        IconButton::new(("plan-save", index), IconName::File)
                            .size(ButtonSize::Compact)
                            .icon_size(IconSize::XSmall)
                            .tooltip(Tooltip::text("Save to .pi-gpui/plans"))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.save_plan_row(index, cx)),
                            ),
                    ),
            )
            .child(div().px(px(12.)).pb(px(6.)).child(body))
            .when_some(preview, |this, (_, hidden)| {
                this.child(
                    div().px(px(8.)).pb(px(6.)).child(
                        Button::new(
                            ("plan-more", index),
                            if expanded {
                                "Show less".to_string()
                            } else {
                                format!("Show full plan ({hidden} more lines)")
                            },
                        )
                        .size(ButtonSize::Compact)
                        .icon(IconName::ChevronDown)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(Row::Tool { expanded, .. }) =
                                this.transcript.rows.get_mut(index)
                            {
                                *expanded = Some(!expanded.unwrap_or(false));
                                this.list_state.splice(index..index + 1, 1);
                                cx.notify();
                            }
                        })),
                    ),
                )
            })
            .when(latest, |this| {
                this.child(
                    h_flex()
                        .px(px(8.))
                        .py(px(8.))
                        .gap(px(6.))
                        .border_t_1()
                        .border_color(colors.border_variant)
                        .child(
                            Button::new(("plan-implement", index), "Implement plan")
                                .style(ButtonStyle::Tinted(TintColor::Accent))
                                .on_click(cx.listener(|this, _, _, cx| this.implement_plan(cx))),
                        )
                        .child(
                            Button::new(("plan-keep", index), "Keep planning")
                                .style(ButtonStyle::Filled)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.keep_planning(index, window, cx)
                                })),
                        ),
                )
            })
            .into_any_element()
    }

    fn save_plan_row(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(Row::Tool { details, .. }) = self.transcript.rows.get(index) else {
            return;
        };
        let Some(plan) = plan_of(details) else {
            return;
        };
        let previous_len = self.transcript.rows.len();
        match save_plan(&self.workspace, &plan) {
            Ok(file) => {
                let shown = file
                    .strip_prefix(&self.workspace)
                    .unwrap_or(&file)
                    .display()
                    .to_string()
                    .replace('\\', "/");
                self.push_notice(Tone::Info, format!("Saved the plan to {shown}"));
            }
            Err(error) => self.push_notice(Tone::Error, format!("Couldn't save the plan: {error}")),
        }
        self.sync_list(previous_len, Vec::new());
        cx.notify();
    }

    /// "Keep planning": drops the card and puts the cursor back in the composer.
    fn keep_planning(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Row::Tool { dismissed, .. }) = self.transcript.rows.get_mut(index) {
            *dismissed = true;
        }
        self.list_state.splice(index..index + 1, 1);
        window.focus(&self.composer.read(cx).focus_handle(cx), cx);
        cx.notify();
    }

    /// "Implement plan": asks pi for the plan as the next message, queued
    /// behind a run that is still going.
    fn implement_plan(&mut self, cx: &mut Context<Self>) {
        let message = "Implement the plan".to_string();
        if self.is_running() {
            self.queued.push(message);
        } else if !self.send_prompt(&message, false, cx) {
            return;
        }
        cx.notify();
    }

    /// Subagent runs side by side, two to a line, each a live card.
    fn render_subagents(
        &self,
        index: usize,
        runs: &[Subagent],
        status: ToolStatus,
        authoritative: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Our own tool keeps the call open while its runs work, so a run still
        // marked running after the call ended was cut off. pi-subagents
        // returns at once and finishes the runs in the background: there the
        // run's own status is the truth.
        let call_running = status == ToolStatus::Running || authoritative;
        let done = runs.iter().filter(|run| run.status != "running").count();
        let mut grid = v_flex().gap(px(6.));
        for (pair, chunk) in runs.chunks(2).enumerate() {
            let mut line = h_flex().w_full().items_start().gap(px(6.));
            for (offset, run) in chunk.iter().enumerate() {
                line = line.child(self.render_subagent_card(
                    index,
                    pair * 2 + offset,
                    run,
                    call_running,
                    cx,
                ));
            }
            if chunk.len() == 1 && runs.len() > 1 {
                line = line.child(div().flex_1());
            }
            grid = grid.child(line);
        }
        v_flex()
            .w_full()
            .gap(px(6.))
            .child(
                h_flex()
                    .h(px(24.))
                    .gap(px(6.))
                    .child(
                        Icon::new(IconName::Fork)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new("Subagents")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new(format!("{done} of {} done", runs.len()))
                            .size(LabelSize::XSmall)
                            .color(Color::Placeholder),
                    ),
            )
            .child(grid)
            .into_any_element()
    }

    fn render_subagent_card(
        &self,
        index: usize,
        position: usize,
        run: &Subagent,
        call_running: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors.clone();
        // A run the call no longer waits on was cut off (stopped, or the app closed).
        let state = match run.status.as_str() {
            "running" if call_running => "running",
            "running" => "stopped",
            other => other,
        };
        let status_icon = match state {
            "running" => Spinner::new()
                .size(IconSize::XSmall)
                .color(Color::Accent)
                .into_any_element(),
            "done" => Icon::new(IconName::Check)
                .size(IconSize::XSmall)
                .color(Color::Success)
                .into_any_element(),
            _ => Icon::new(IconName::Close)
                .size(IconSize::XSmall)
                .color(Color::Error)
                .into_any_element(),
        };
        let elapsed = run.started_at.map(|start| {
            let end = run
                .ended_at
                .unwrap_or_else(|| if state == "running" { now_ms() } else { start });
            (end - start).max(0) as u64
        });
        let target = run
            .session_file
            .as_ref()
            .and_then(|file| match self.link_states.get(file) {
                Some(LinkState::Session { workspace, .. }) => cx
                    .try_global::<KnownProjects>()
                    .and_then(|projects| projects.find(workspace))
                    .map(|project| (project.clone(), file.clone())),
                _ => None,
            });
        let footer = match state {
            "running" if !run.last_tool.is_empty() => run.last_tool.clone(),
            "running" => "Starting…".to_string(),
            "stopped" => "Stopped".to_string(),
            _ => {
                let mut parts = Vec::new();
                if run.tokens > 0 {
                    parts.push(format!("{} tokens", format_tokens(run.tokens)));
                }
                if target.is_some() {
                    parts.push("Open session".to_string());
                }
                if state == "failed" {
                    parts.insert(0, "Failed".to_string());
                }
                parts.join(" · ")
            }
        };
        let openable = target.is_some();
        v_flex()
            .id(ElementId::Name(
                format!("subagent:{index}:{position}").into(),
            ))
            .flex_1()
            .min_w(px(0.))
            .px(px(10.))
            .py(px(8.))
            .gap(px(3.))
            .rounded(px(8.))
            .border_1()
            .border_color(if state == "running" {
                colors.text_accent.opacity(0.35)
            } else {
                colors.border_variant
            })
            .bg(colors.elevated_surface_background)
            .when(openable, |this| {
                this.cursor_pointer()
                    .hover(|style| style.border_color(colors.border))
                    .tooltip(Tooltip::text("Open this subagent's session"))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        if let Some((workspace, file)) = target.clone() {
                            cx.emit(ChatEvent::OpenSession { workspace, file });
                        }
                    }))
            })
            .child(
                h_flex()
                    .gap(px(6.))
                    .child(status_icon)
                    .child(
                        div().flex_1().min_w(px(0.)).child(
                            Label::new(run.name.clone())
                                .size(LabelSize::Small)
                                .weight(FontWeight::MEDIUM)
                                .truncate(),
                        ),
                    )
                    .when_some(elapsed, |this, ms| {
                        let text = if ms < 60_000 {
                            format!("{} s", ms / 1000)
                        } else {
                            format_duration(ms)
                        };
                        this.child(
                            Label::new(text)
                                .size(LabelSize::XSmall)
                                .color(Color::Placeholder),
                        )
                    }),
            )
            .when(!run.brief.is_empty(), |this| {
                this.child(
                    div().w_full().child(
                        Label::new(run.brief.replace('\n', " "))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted)
                            .truncate(),
                    ),
                )
            })
            .when(!footer.is_empty(), |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .gap(px(4.))
                        .child({
                            let label =
                                Label::new(footer)
                                    .size(LabelSize::XSmall)
                                    .color(if openable {
                                        Color::Accent
                                    } else {
                                        Color::Placeholder
                                    });
                            div().flex_1().min_w(px(0.)).child(if state == "running" {
                                label.monospace().truncate()
                            } else {
                                label.truncate()
                            })
                        })
                        .when(openable, |this| {
                            this.child(
                                Icon::new(IconName::ChevronRight)
                                    .size(IconSize::XSmall)
                                    .color(Color::Accent),
                            )
                        }),
                )
            })
            .into_any_element()
    }

    /// Subagents at work right now, across the transcript, and the row of the
    /// newest call that started them.
    /// Subagent runs still working, and the row that shows them: ours and
    /// pi-subagents' alike, because both are how work happens in the background.
    pub(super) fn running_subagents(&self) -> Option<(usize, usize)> {
        let mut count = 0;
        let mut last = None;
        for (index, row) in self.transcript.rows.iter().enumerate() {
            let Row::Tool { name, details, .. } = row else {
                continue;
            };
            let runs = if name == "pi_gpui_subagent" {
                subagents_of(details)
            } else if name == "subagent" {
                external_run(details)
                    .and_then(|(id, _)| self.external_runs.get(&id).cloned())
                    .unwrap_or_default()
            } else {
                continue;
            };
            let running = runs.iter().filter(|run| run.status == "running").count();
            if running > 0 {
                count += running;
                last = Some(index);
            }
        }
        last.map(|row| (count, row))
    }

    /// "2 subagents running", above the composer; jumps to their cards.
    pub(super) fn render_subagents_pill(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (count, row) = self.running_subagents()?;
        let colors = cx.theme().colors.clone();
        let pill = h_flex()
            .id("subagents-pill")
            .h(px(22.))
            .px(px(8.))
            .gap(px(6.))
            .rounded_full()
            .bg(colors.text_accent.opacity(0.12))
            .cursor_pointer()
            .hover(|style| style.bg(colors.text_accent.opacity(0.2)))
            .tooltip(Tooltip::text("Show the subagents"))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.list_state.scroll_to_reveal_item(row);
                cx.notify();
            }))
            .child(
                Icon::new(IconName::Fork)
                    .size(IconSize::XSmall)
                    .color(Color::Accent),
            )
            .child(
                Label::new(if count == 1 {
                    "1 subagent running".to_string()
                } else {
                    format!("{count} subagents running")
                })
                .size(LabelSize::XSmall)
                .color(Color::Accent),
            );
        // Beside its sibling lines, not stretched across the column.
        Some(h_flex().child(pill).into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_parse_and_slug() {
        let plan =
            plan_of(&json!({ "plan": { "title": " Add dark mode! ", "markdown": "1. Do it\n" } }))
                .unwrap();
        assert_eq!(
            (plan.title.as_str(), plan.markdown.as_str()),
            ("Add dark mode!", "1. Do it")
        );
        assert_eq!(
            plan_of(&json!({ "plan": { "markdown": "x" } }))
                .unwrap()
                .title,
            "Plan"
        );
        assert!(plan_of(&json!({ "plan": { "title": "t", "markdown": "  " } })).is_none());
        assert!(plan_of(&Value::Null).is_none());
        assert_eq!(plan_slug("Add dark mode!"), "add-dark-mode");
        assert_eq!(plan_slug("  Über -- café "), "ber-caf");
        assert_eq!(plan_slug("!!!"), "plan");
        assert!(plan_preview("a\nb").is_none());
        let long = (0..30)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(plan_preview(&long).unwrap().1, 30 - PLAN_PREVIEW_LINES);
    }

    #[test]
    fn saving_a_plan_keeps_older_ones() {
        let workspace =
            std::env::temp_dir().join(format!("pi-gpui-plan-test-{}", std::process::id()));
        let plan = |markdown: &str| Plan {
            title: "Ship it".into(),
            markdown: markdown.into(),
        };
        let first = save_plan(&workspace, &plan("one")).unwrap();
        assert!(first.ends_with(".pi-gpui/plans/ship-it.md"));
        assert_eq!(save_plan(&workspace, &plan("one")).unwrap(), first);
        assert!(
            save_plan(&workspace, &plan("two"))
                .unwrap()
                .ends_with("ship-it-2.md")
        );
        std::fs::remove_dir_all(&workspace).ok();
    }

    #[test]
    fn live_status_file_drives_the_card() {
        let status = json!({ "state": "running", "steps": [
            { "agent": "worker", "description": "port the palette", "status": "running",
              "startedAt": 10, "tokens": { "total": 4200 }, "currentTool": "bash",
              "sessionFile": "/tmp/run.jsonl" }
        ]});
        let runs = live_runs(&status);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].name, "worker");
        assert_eq!(runs[0].brief, "port the palette");
        assert_eq!(runs[0].status, "running");
        assert_eq!(runs[0].tokens, 4200);
        assert_eq!(runs[0].last_tool, "bash");

        // Finished: the card stops spinning and shows the outcome.
        let done = json!({ "state": "complete", "steps": [
            { "agent": "worker", "status": "complete", "startedAt": 10, "endedAt": 25 }
        ]});
        assert_eq!(live_runs(&done)[0].status, "done");
        assert_eq!(live_runs(&done)[0].ended_at, Some(25));
        assert!(live_runs(&json!({ "state": "running" })).is_empty());
    }

    #[test]
    fn external_pi_subagents_runs_and_launches() {
        // Completion: pi-subagents sends one record per run.
        let done = json!({ "mode": "single", "runs": [
            { "agent": "explorer", "task": "map auth", "status": "complete",
              "startedAt": 1, "endedAt": 2, "usage": { "totalTokens": 1200 },
              "lastTool": "read", "sessionFile": "/tmp/a.jsonl" }
        ]});
        let runs = external_subagents_of(&done);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].name, "explorer");
        assert_eq!(runs[0].status, "done");
        assert_eq!(runs[0].tokens, 1200);
        assert_eq!(
            runs[0].session_file.as_deref(),
            Some(Path::new("/tmp/a.jsonl"))
        );

        // Launch: only the async ids, one card, still running.
        let started = json!({ "mode": "single", "runId": "r1", "asyncId": "r1",
                              "asyncDir": "/tmp/runs/r1", "lifecycleStatus": "running" });
        let runs = external_subagents_of(&started);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, "running");

        // Management calls and plain results draw no card.
        assert!(external_subagents_of(&json!({ "mode": "management", "results": [] })).is_empty());
    }

    #[test]
    fn subagents_parse_from_details() {
        let details = json!({ "subagents": [
            { "name": "Scout", "brief": "Look", "status": "done", "startedAt": 1, "endedAt": 5, "tokens": 1200, "sessionFile": "/s/a.jsonl" },
            { "status": "running", "lastTool": "read src/main.rs" },
        ] });
        let runs = subagents_of(&details);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].tokens, 1200);
        assert_eq!(runs[0].status, "done");
        assert_eq!(
            runs[0].session_file.as_deref(),
            Some(Path::new("/s/a.jsonl"))
        );
        assert_eq!(
            (runs[1].name.as_str(), runs[1].last_tool.as_str()),
            ("Subagent", "read src/main.rs")
        );
        assert!(subagents_of(&json!({})).is_empty());
        assert_eq!(session_files(&details), [PathBuf::from("/s/a.jsonl")]);
    }
}
