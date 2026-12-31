//! Ratatui V2 Mission Control rendering views (`Ctrl+B` `ActionCard` Inbox modal,
//! adaptive 9-tab Inspector header, `Crew` + Memory, `Missions` + Schedules + Deployments,
//! and `Mesh` + Principals + Channels).

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Offset, Rect};
use ratatui::style::Style;
use ratatui::symbols;
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Cell as TableCell, Clear, Fill, LineGauge, List, ListItem, Paragraph, Row,
    Shadow, Table, Tabs, Wrap, dimmed,
};
use unicode_width::UnicodeWidthStr;

use epicradle_types::{
    AttentionLevel, CrewmateStatus, DeploymentStatus, MemoryFactStatus, MemoryTier, MissionStatus,
    NodeStatus, ScheduleStatus,
};

use crate::app::{InspectorTab, Model};
use crate::hitmap::{RegionId, Track};

impl Model {
    /// Use the same measured widths for drawing and hit testing.
    pub(crate) fn render_inspector_tabs_adaptive(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let tabs = &InspectorTab::ALL;
        let width =
            |group: &[InspectorTab]| group.iter().map(|t| t.title().len() + 1).sum::<usize>() - 1;
        let split = if width(tabs) <= usize::from(area.width) {
            tabs.len()
        } else {
            5
        };
        for (row, group) in [&tabs[..split], &tabs[split..]].into_iter().enumerate() {
            if row >= usize::from(area.height) {
                break;
            }
            let rect = Rect::new(area.x, area.y + row as u16, area.width, 1);
            if group.is_empty() {
                frame.render_widget(Fill::new("─").style(self.theme.inactive_border()), rect);
                break;
            }
            let labels = group
                .iter()
                .map(|t| Line::styled(t.title(), self.tab_label_style(*t)));
            let bar = Tabs::new(labels)
                .select(group.iter().position(|t| *t == self.inspector_tab))
                .padding("", "")
                .divider(Span::styled(" ", self.theme.inactive_border()))
                .highlight_style(
                    Style::new()
                        .fg(self.theme.on_accent())
                        .bg(self.theme.accent),
                );
            frame.render_widget(bar, rect);
            self.register_tab_hit_row(group, rect);
        }
    }

    fn tab_label_style(&self, tab: InspectorTab) -> Style {
        if tab == self.inspector_tab {
            Style::new().fg(self.theme.accent).bold()
        } else if self.hovered == Some(RegionId::InspectorTab(tab)) {
            Style::new().fg(self.theme.hover)
        } else {
            self.theme.muted_style()
        }
    }

    fn register_tab_hit_row(&mut self, tabs: &[InspectorTab], row_area: Rect) {
        if row_area.height == 0 {
            return;
        }
        let mut tx = row_area.x;
        for (i, tab) in tabs.iter().enumerate() {
            let item_w = tab.title().width() as u16;
            if tx >= row_area.right() {
                break;
            }
            let clamped_w = item_w.min(row_area.right() - tx);
            self.hitmap.push(
                Rect::new(tx, row_area.y, clamped_w, 1),
                RegionId::InspectorTab(*tab),
            );
            tx = tx.saturating_add(item_w);
            if i + 1 < tabs.len() {
                tx = tx.saturating_add(1);
            }
        }
    }

    /// Renders the `Ctrl+B` floating `ActionCard` Inbox overlay (`dimmed` backdrop + `Shadow`).
    pub(crate) fn render_inbox_overlay(&mut self, frame: &mut Frame<'_>) {
        self.hitmap.push(frame.area(), RegionId::ModalBackdrop);

        let popup = frame
            .area()
            .centered(Constraint::Percentage(84), Constraint::Percentage(78));
        let popup = if self.modal_zoom { frame.area() } else { popup };
        frame.render_widget(Clear, popup);
        frame.render_widget(
            Fill::new(" ").style(Style::new().bg(self.theme.surface_bg)),
            popup,
        );

        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .padding(ratatui::widgets::Padding::horizontal(1))
            .title(Line::from(vec![
                Span::styled(
                    format!(
                        " ★ Inbox ({} pending) ",
                        self.control_plane.pending_cards.len()
                    ),
                    Style::new().fg(self.theme.accent).bold(),
                ),
                Span::styled(
                    "↑/↓ card • ←/→ option • Enter resolve • d dismiss • Esc close ",
                    self.theme.muted_style(),
                ),
            ]))
            .border_style(self.theme.active_border())
            .style(Style::new().bg(self.theme.surface_bg))
            .shadow(Shadow::custom(dimmed()).offset(Offset::new(2, 1)));
        let inner = block.inner(popup);
        frame.render_widget(block, popup);
        self.modal_controls(frame, popup);

        if inner.height < 4 || inner.width < 24 {
            return;
        }

        let [body_area, footer_area] = inner.layout(&Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(1),
        ]));

        let [list_area, detail_area] =
            body_area.layout(&if body_area.width < 56 && body_area.height >= 9 {
                Layout::vertical([Constraint::Length(4), Constraint::Fill(1)])
            } else {
                Layout::horizontal([Constraint::Percentage(42), Constraint::Percentage(58)])
            });

        if self.control_plane.pending_cards.is_empty() {
            frame.render_widget(
                Paragraph::new("Inbox zero — every request is handled.\nPress `r` or click `[↻ Refresh]` to poll latest updates.")
                    .style(self.theme.muted_style())
                    .wrap(Wrap { trim: false }),
                body_area,
            );
        } else {
            let items: Vec<ListItem<'_>> = self
                .control_plane
                .pending_cards
                .iter()
                .enumerate()
                .map(|(i, card)| {
                    let attn_color = match card.attention {
                        AttentionLevel::Urgent => self.theme.danger,
                        AttentionLevel::ActionRequired => self.theme.warn,
                        AttentionLevel::Digest => self.theme.accent,
                        AttentionLevel::Silent => self.theme.muted,
                    };
                    let mut tag = Style::new().fg(attn_color).bold();
                    if card.attention == AttentionLevel::Urgent {
                        tag = tag.underlined().underline_color(self.theme.danger);
                    }
                    let selected = i == self.inbox_selected;
                    let prefix = if selected { "▶ " } else { "  " };
                    ListItem::new(Line::from(vec![
                        Span::styled(prefix, Style::new().fg(self.theme.accent)),
                        Span::styled(format!("[{}] ", crate::words::words(&card.attention)), tag),
                        Span::styled(card.title.clone(), Style::new().fg(self.theme.text)),
                    ]))
                })
                .collect();

            self.inbox_list_state.select(Some(
                self.inbox_selected
                    .min(self.control_plane.pending_cards.len().saturating_sub(1)),
            ));
            let list = List::new(items)
                .highlight_style(Style::new().bg(self.theme.chip_bg).bold())
                .block(
                    Block::bordered()
                        .title(" Queue ")
                        .border_style(self.theme.inactive_border()),
                );
            frame.render_stateful_widget(list, list_area, &mut self.inbox_list_state);

            let list_inner = Rect::new(
                list_area.x.saturating_add(1),
                list_area.y.saturating_add(1),
                list_area.width.saturating_sub(2),
                list_area.height.saturating_sub(2),
            );
            let offset = self.inbox_list_state.offset();
            for row_idx in 0..usize::from(list_inner.height) {
                let item_idx = offset + row_idx;
                if item_idx < self.control_plane.pending_cards.len() {
                    self.hitmap.push(
                        Rect::new(
                            list_inner.x,
                            list_inner.y + row_idx as u16,
                            list_inner.width,
                            1,
                        ),
                        RegionId::InboxCardRow(item_idx),
                    );
                }
            }
            if self.control_plane.pending_cards.len() > usize::from(list_inner.height) {
                self.track(
                    frame,
                    Rect::new(list_inner.right(), list_inner.y, 1, list_inner.height),
                    Track::Inbox,
                    self.control_plane.pending_cards.len() - 1,
                );
            }

            let sel_idx = self
                .inbox_selected
                .min(self.control_plane.pending_cards.len().saturating_sub(1));
            let card = self.control_plane.pending_cards[sel_idx].clone();
            let detail_block = Block::bordered()
                .title(format!(
                    " {} ",
                    crate::words::sentence(&crate::words::words(&card.kind))
                ))
                .border_style(self.theme.inactive_border());
            let d_inner = detail_block.inner(detail_area);
            frame.render_widget(detail_block, detail_area);

            if d_inner.height >= 3 {
                let [text_area, opts_area] = d_inner.layout(&Layout::vertical([
                    Constraint::Fill(1),
                    Constraint::Length(1),
                ]));
                let body = format!(
                    "{}\nPriority: {}\n\n{}",
                    card.title,
                    crate::words::words(&card.attention),
                    card.summary
                );
                if self.inbox_detail != Some(card.id) {
                    self.inbox_detail = Some(card.id);
                    self.inbox_scroll = 0;
                }
                let lines: Vec<_> = crate::app::cell_rows(&body, usize::from(text_area.width))
                    .map(Line::raw)
                    .collect();
                let max = lines.len().saturating_sub(usize::from(text_area.height));
                self.inbox_scroll = self.inbox_scroll.min(max);
                frame.render_widget(
                    crate::app::visible_rows(lines, self.inbox_scroll, text_area.height)
                        .style(Style::new().fg(self.theme.text)),
                    text_area,
                );
                self.hitmap.push(text_area, RegionId::InboxBody);
                if max > 0 {
                    self.track(
                        frame,
                        Rect::new(text_area.right(), text_area.y, 1, text_area.height),
                        Track::InboxDetail,
                        max,
                    );
                }

                // Keep every option reachable even when the complete strip won't fit.
                let overflow = card
                    .options
                    .iter()
                    .map(|o| o.label.width() + 3)
                    .sum::<usize>()
                    + 1
                    > usize::from(opts_area.width);
                let mut bx = opts_area.x;
                if overflow {
                    self.button(
                        frame,
                        Rect::new(bx, opts_area.y, 3, 1),
                        " ‹ ",
                        RegionId::InboxStep(false),
                        self.theme.secondary,
                    );
                    self.button(
                        frame,
                        Rect::new(opts_area.right() - 3, opts_area.y, 3, 1),
                        " › ",
                        RegionId::InboxStep(true),
                        self.theme.secondary,
                    );
                    bx += 3;
                }
                for (opt_i, opt) in card.options.iter().enumerate() {
                    if overflow && opt_i != self.inbox_option_selected {
                        continue;
                    }
                    let selected_opt = opt_i == self.inbox_option_selected;
                    let hovered_opt = self.hovered == Some(RegionId::InboxOptionButton(opt_i));
                    let color = match opt.style.as_str() {
                        "primary" => self.theme.ok,
                        "danger" => self.theme.danger,
                        _ => self.theme.accent,
                    };
                    let label = if overflow {
                        opt.label.clone()
                    } else if selected_opt {
                        format!("[▸ {}]", opt.label)
                    } else {
                        format!("[{}]", opt.label)
                    };
                    let w = if overflow {
                        opts_area.width.saturating_sub(6)
                    } else {
                        label.width() as u16
                    };
                    let btn_rect = Rect::new(bx, opts_area.y, w, 1);
                    let mut st = self.theme.pill_style(color, hovered_opt || selected_opt);
                    if selected_opt {
                        st = st.bold().underlined().underline_color(color);
                    }
                    frame.render_widget(Line::styled(label, st), btn_rect);
                    self.hitmap
                        .push(btn_rect, RegionId::InboxOptionButton(opt_i));
                    bx = bx.saturating_add(w + 1);
                }
            }
        }

        // Bottom modal bar: Briefing + Refresh
        let compact = footer_area.width < 37;
        let mut pills = vec![
            (
                if compact { "Brief" } else { "[📋 Briefing]" },
                RegionId::InboxBriefingButton,
                self.theme.secondary,
            ),
            (
                if compact { "Refresh" } else { "[↻ Refresh]" },
                RegionId::RefreshControlPlaneButton,
                self.theme.accent,
            ),
        ];
        if !self.control_plane.pending_cards.is_empty() {
            pills.push((
                if compact { "Dismiss" } else { "[Dismiss]" },
                RegionId::DismissCard,
                self.theme.warn,
            ));
        }
        self.render_action_pills_row(frame, footer_area, &pills);
    }

    /// Renders the `Crew` Inspector tab: registered Crewmates + Provenance-Tiered `MemoryFact`s.
    pub(crate) fn render_crew_tab(&mut self, frame: &mut Frame<'_>, area: Rect) {
        if self.control_plane.crewmates.is_empty()
            && self.control_plane.memory_facts.is_empty()
            && self.archives.crew.is_empty()
        {
            self.render_empty_tab(
                frame,
                area,
                "Crew are long-lived helpers that keep their own memory between chats. You have none yet. Create one in a terminal with `epicradle crewmate --help`.",
            );
            return;
        }
        if area.height < 8 {
            return;
        }
        let [crew_area, mem_area, action_area] = area.layout(&Layout::vertical([
            Constraint::Percentage(46),
            Constraint::Fill(1),
            Constraint::Length(if area.width < 30 {
                3
            } else if area.width < 54 {
                2
            } else {
                1
            }),
        ]));

        let visible = usize::from(crew_area.height.saturating_sub(3)).max(1);
        let first = (self.selected_crewmate + 1).saturating_sub(visible);
        let crew_rows: Vec<Row<'_>> = if self.control_plane.crewmates.is_empty() {
            vec![Row::new([
                "—",
                "none",
                "Register via `epicradle crewmate create`",
                "",
            ])]
        } else {
            self.control_plane
                .crewmates
                .iter()
                .enumerate()
                .map(|(i, cm)| {
                    let st_color = match cm.status {
                        CrewmateStatus::Active => self.theme.ok,
                        CrewmateStatus::Paused => self.theme.warn,
                        CrewmateStatus::Archived => self.theme.muted,
                    };
                    let cap = cm
                        .daily_budget_usd
                        .map_or_else(|| "∞".into(), |v| format!("${v:.2}/d"));
                    let marker = if i == self.selected_crewmate {
                        "▶ "
                    } else {
                        "  "
                    };
                    Row::new(vec![
                        TableCell::from(format!("{marker}{}", cm.slug)),
                        TableCell::from(crate::words::sentence(&crate::words::words(&cm.status)))
                            .style(Style::new().fg(st_color)),
                        TableCell::from(cm.model.clone()),
                        TableCell::from(cap),
                    ])
                })
                .collect()
        };

        let crew_table = Table::new(
            crew_rows.into_iter().skip(first),
            [
                Constraint::Percentage(28),
                Constraint::Length(10),
                Constraint::Fill(1),
                Constraint::Length(9),
            ],
        )
        .header(
            Row::new(vec!["Crewmate", "Status", "Model", "Cap"])
                .style(Style::new().fg(self.theme.accent).bold()),
        )
        .block(
            Block::bordered()
                .title(format!(
                    " Crewmates ({}) · {} archived ",
                    self.control_plane.crewmates.len(),
                    self.archives.crew.len()
                ))
                .border_style(self.theme.inactive_border()),
        );
        frame.render_widget(crew_table, crew_area);
        for i in (first..self.control_plane.crewmates.len()).take(visible) {
            let y = crew_area.y.saturating_add(2 + (i - first) as u16);
            if y + 1 < crew_area.bottom() {
                self.hitmap.push(
                    Rect::new(crew_area.x + 1, y, crew_area.width.saturating_sub(2), 1),
                    RegionId::CrewmateRow(i),
                );
            }
        }

        let visible = usize::from(mem_area.height.saturating_sub(3)).max(1);
        let first = (self.selected_memory_fact + 1).saturating_sub(visible);
        let mem_rows: Vec<Row<'_>> = if self.control_plane.memory_facts.is_empty() {
            vec![Row::new(["—", "—", "no persistent memory facts yet"])]
        } else {
            self.control_plane
                .memory_facts
                .iter()
                .enumerate()
                .map(|(i, fact)| {
                    let tier_label = match fact.tier {
                        MemoryTier::PolicyDirective => "Directive",
                        MemoryTier::VerifiedFact => "Verified",
                        MemoryTier::ObservedHypothesis => "Observed",
                    };
                    let mut st_style = Style::new().fg(match fact.status {
                        MemoryFactStatus::Active => self.theme.ok,
                        MemoryFactStatus::Stale => self.theme.warn,
                        MemoryFactStatus::Superseded | MemoryFactStatus::Archived => {
                            self.theme.muted
                        }
                    });
                    if fact.status == MemoryFactStatus::Stale {
                        st_style = st_style.underlined().underline_color(self.theme.warn);
                    }
                    let marker = if i == self.selected_memory_fact {
                        "▶ "
                    } else {
                        "  "
                    };
                    Row::new(vec![
                        TableCell::from(format!("{marker}{tier_label}")),
                        TableCell::from(crate::words::sentence(&crate::words::words(&fact.status)))
                            .style(st_style),
                        TableCell::from(format!("{}: {}", fact.key, fact.content)),
                    ])
                })
                .collect()
        };

        let mem_table = Table::new(
            mem_rows.into_iter().skip(first),
            [
                Constraint::Length(12),
                Constraint::Length(11),
                Constraint::Fill(1),
            ],
        )
        .header(
            Row::new(vec!["Tier", "State", "Key / Fact"])
                .style(Style::new().fg(self.theme.accent).bold()),
        )
        .block(
            Block::bordered()
                .title(format!(
                    " Provenance Memory ({}) ",
                    self.control_plane.memory_facts.len()
                ))
                .border_style(self.theme.inactive_border()),
        );
        frame.render_widget(mem_table, mem_area);
        for i in (first..self.control_plane.memory_facts.len()).take(visible) {
            let y = mem_area.y.saturating_add(2 + (i - first) as u16);
            if y + 1 < mem_area.bottom() {
                self.hitmap.push(
                    Rect::new(mem_area.x + 1, y, mem_area.width.saturating_sub(2), 1),
                    RegionId::MemoryFactRow(i),
                );
            }
        }

        self.render_action_pills_row(
            frame,
            action_area,
            &[
                ("[Manage]", RegionId::Manage, self.theme.accent),
                (
                    "[Front Desk]",
                    RegionId::OpenCrewmateFrontDesk,
                    self.theme.accent,
                ),
                ("[↑ Promote]", RegionId::PromoteMemoryButton, self.theme.ok),
                (
                    "[↻ Refresh]",
                    RegionId::RefreshControlPlaneButton,
                    self.theme.secondary,
                ),
            ],
        );
    }

    /// Renders the `Missions` Inspector tab: Spec-DAG Missions + Schedules + Artifacts & Deployments.
    pub(crate) fn render_missions_tab(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let cp = &self.control_plane;
        if cp.missions.is_empty()
            && self.archives.missions.is_empty()
            && cp.schedules.is_empty()
            && cp.artifacts.is_empty()
            && cp.deployments.is_empty()
        {
            self.render_empty_tab(
                frame,
                area,
                "Missions are multi-step jobs that survive a restart, with schedules and deployments beside them. You have none yet. Create one in a terminal with `epicradle mission --help`.",
            );
            return;
        }
        if area.height < 11 {
            return;
        }
        let [missions_area, gauge_area, sched_area, art_area, action_area] =
            area.layout(&Layout::vertical([
                Constraint::Percentage(32),
                Constraint::Length(1),
                Constraint::Percentage(28),
                Constraint::Fill(1),
                Constraint::Length(if area.width < 30 {
                    3
                } else if area.width < 57 {
                    2
                } else {
                    1
                }),
            ]));

        let visible = usize::from(missions_area.height.saturating_sub(3)).max(1);
        let first = (self.selected_mission + 1).saturating_sub(visible);
        let mission_rows: Vec<Row<'_>> = if self.control_plane.missions.is_empty() {
            vec![Row::new(["—", "none", "No missions"])]
        } else {
            self.control_plane
                .missions
                .iter()
                .enumerate()
                .map(|(i, m)| {
                    let st_color = match m.status {
                        MissionStatus::Archived => self.theme.muted,
                        MissionStatus::Completed => self.theme.ok,
                        MissionStatus::Running | MissionStatus::Pending => self.theme.accent,
                        MissionStatus::Paused => self.theme.warn,
                        MissionStatus::Failed | MissionStatus::Cancelled => self.theme.danger,
                    };
                    let marker = if i == self.selected_mission {
                        "▶ "
                    } else {
                        "  "
                    };
                    Row::new(vec![
                        TableCell::from(format!("{marker}{}", m.slug)),
                        TableCell::from(crate::words::sentence(&crate::words::words(&m.status)))
                            .style(Style::new().fg(st_color)),
                        TableCell::from(m.goal.clone()),
                    ])
                })
                .collect()
        };

        frame.render_widget(
            Table::new(
                mission_rows.into_iter().skip(first),
                [
                    Constraint::Percentage(30),
                    Constraint::Length(11),
                    Constraint::Fill(1),
                ],
            )
            .header(
                Row::new(vec!["Mission", "Status", "Goal"])
                    .style(Style::new().fg(self.theme.accent).bold()),
            )
            .block(
                Block::bordered()
                    .title(format!(
                        " Missions ({}) · {} archived ",
                        self.control_plane.missions.len(),
                        self.archives.missions.len()
                    ))
                    .border_style(self.theme.inactive_border()),
            ),
            missions_area,
        );
        for i in (first..self.control_plane.missions.len()).take(visible) {
            let y = missions_area.y.saturating_add(2 + (i - first) as u16);
            if y + 1 < missions_area.bottom() {
                self.hitmap.push(
                    Rect::new(
                        missions_area.x + 1,
                        y,
                        missions_area.width.saturating_sub(2),
                        1,
                    ),
                    RegionId::MissionRow(i),
                );
            }
        }

        // Ratatui LineGauge showing selected mission completion or verification receipts.
        let (ratio, label) = self
            .control_plane
            .missions
            .get(self.selected_mission)
            .map_or_else(
                || (0.0, "No active mission".to_owned()),
                |m| {
                    let total = m
                        .dag_json
                        .get("nodes")
                        .and_then(|v| v.as_array())
                        .map_or(0, Vec::len);
                    let done =
                        m.dag_json
                            .get("nodes")
                            .and_then(|v| v.as_array())
                            .map_or(0, |arr| {
                                arr.iter()
                                    .filter(|n| {
                                        n.get("status").and_then(|s| s.as_str())
                                            == Some("completed")
                                    })
                                    .count()
                            });
                    let r = if total == 0 {
                        if m.status == MissionStatus::Completed {
                            1.0
                        } else {
                            0.0
                        }
                    } else {
                        (done as f64 / total as f64).clamp(0.0, 1.0)
                    };
                    (
                        r,
                        format!(
                            "{}: {done}/{total} nodes ({} receipts)",
                            m.slug,
                            m.verification_receipts.len()
                        ),
                    )
                },
            );
        frame.render_widget(
            LineGauge::default()
                .ratio(ratio)
                .label(label)
                .filled_symbol(symbols::line::THICK.horizontal)
                .unfilled_symbol(symbols::line::THICK.horizontal)
                .filled_style(Style::new().fg(self.theme.ok))
                .unfilled_style(Style::new().fg(self.theme.border_dim)),
            gauge_area,
        );

        let visible = usize::from(sched_area.height.saturating_sub(3)).max(1);
        let first = (self.selected_schedule + 1).saturating_sub(visible);
        let sched_rows: Vec<Row<'_>> = if self.control_plane.schedules.is_empty() {
            vec![Row::new(["—", "none", "No schedules"])]
        } else {
            self.control_plane
                .schedules
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let st_color = match s.status {
                        ScheduleStatus::Active => self.theme.ok,
                        ScheduleStatus::Paused => self.theme.warn,
                        ScheduleStatus::Disabled => self.theme.muted,
                    };
                    let marker = if i == self.selected_schedule {
                        "▶ "
                    } else {
                        "  "
                    };
                    Row::new(vec![
                        TableCell::from(format!("{marker}{}", s.slug)),
                        TableCell::from(crate::words::sentence(&crate::words::words(&s.status)))
                            .style(Style::new().fg(st_color)),
                        TableCell::from(crate::words::sentence(&crate::words::words(&s.trigger))),
                    ])
                })
                .collect()
        };
        frame.render_widget(
            Table::new(
                sched_rows.into_iter().skip(first),
                [
                    Constraint::Percentage(32),
                    Constraint::Length(10),
                    Constraint::Fill(1),
                ],
            )
            .header(
                Row::new(vec!["Schedule", "Status", "Trigger"])
                    .style(Style::new().fg(self.theme.accent).bold()),
            )
            .block(
                Block::bordered()
                    .title(format!(
                        " Schedules ({}) ",
                        self.control_plane.schedules.len()
                    ))
                    .border_style(self.theme.inactive_border()),
            ),
            sched_area,
        );
        for i in (first..self.control_plane.schedules.len()).take(visible) {
            let y = sched_area.y.saturating_add(2 + (i - first) as u16);
            if y + 1 < sched_area.bottom() {
                self.hitmap.push(
                    Rect::new(sched_area.x + 1, y, sched_area.width.saturating_sub(2), 1),
                    RegionId::ScheduleRow(i),
                );
            }
        }

        let visible = usize::from(art_area.height.saturating_sub(3)).max(1);
        let first = (self.selected_artifact + 1).saturating_sub(visible);
        let art_rows: Vec<Row<'_>> = if self.control_plane.artifacts.is_empty()
            && self.control_plane.deployments.is_empty()
        {
            vec![Row::new(["—", "—", "No artifacts or deployments"])]
        } else {
            let mut rows = Vec::new();
            for (i, a) in self.control_plane.artifacts.iter().enumerate() {
                let marker = if i == self.selected_artifact {
                    "▶ "
                } else {
                    "  "
                };
                rows.push(Row::new(vec![
                    TableCell::from(format!("{marker}{} v{}", a.slug, a.version)),
                    TableCell::from(crate::words::sentence(&crate::words::words(&a.kind))),
                    TableCell::from(format!("cas:{}", a.blob_hash.short())),
                ]));
            }
            for d in &self.control_plane.deployments {
                let color = match d.status {
                    DeploymentStatus::Active => self.theme.ok,
                    DeploymentStatus::Planned => self.theme.warn,
                    DeploymentStatus::Expired | DeploymentStatus::Destroyed => self.theme.muted,
                    DeploymentStatus::Failed => self.theme.danger,
                };
                rows.push(Row::new(vec![
                    TableCell::from(format!("  🚀 {}", d.artifact_slug)),
                    TableCell::from(d.target.as_str().to_owned()),
                    TableCell::from(crate::words::sentence(&crate::words::words(&d.status)))
                        .style(Style::new().fg(color)),
                ]));
            }
            rows
        };
        frame.render_widget(
            Table::new(
                art_rows.into_iter().skip(first),
                [
                    Constraint::Percentage(38),
                    Constraint::Length(17),
                    Constraint::Fill(1),
                ],
            )
            .header(
                Row::new(vec!["Artifact / Deploy", "Kind / Target", "Digest / State"])
                    .style(Style::new().fg(self.theme.accent).bold()),
            )
            .block(
                Block::bordered()
                    .title(format!(
                        " Artifacts ({}) & Deployments ({}) ",
                        self.control_plane.artifacts.len(),
                        self.control_plane.deployments.len()
                    ))
                    .border_style(self.theme.inactive_border()),
            ),
            art_area,
        );
        for i in (first..self.control_plane.artifacts.len()).take(visible) {
            let y = art_area.y.saturating_add(2 + (i - first) as u16);
            if y + 1 < art_area.bottom() {
                self.hitmap.push(
                    Rect::new(art_area.x + 1, y, art_area.width.saturating_sub(2), 1),
                    RegionId::ArtifactRow(i),
                );
            }
        }

        self.render_action_pills_row(
            frame,
            action_area,
            &[
                ("[Manage]", RegionId::Manage, self.theme.accent),
                ("[▶ Run/Resume]", RegionId::RunMissionButton, self.theme.ok),
                ("[⚡ Tick]", RegionId::TickScheduleButton, self.theme.accent),
                (
                    "[🚀 Deploy]",
                    RegionId::DeployArtifactButton,
                    self.theme.secondary,
                ),
                ("[♻ Reap]", RegionId::ReapDeploymentsButton, self.theme.warn),
            ],
        );
    }

    /// Renders the `Mesh` Inspector tab: Local capabilities, Peer Mesh nodes, Shared Principals & Channels.
    pub(crate) fn render_mesh_tab(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let cp = &self.control_plane;
        if cp.mesh_nodes.is_empty()
            && cp.shared_principals.is_empty()
            && cp.channel_bridges.is_empty()
        {
            let this_machine = cp
                .local_capabilities
                .as_ref()
                .map_or_else(String::new, |c| {
                    format!(
                        " This machine ({}/{}) has room for {} jobs at once.",
                        c.os, c.arch, c.max_concurrent_slots
                    )
                });
            self.render_empty_tab(
                frame,
                area,
                &format!(
                    "The mesh links other machines that can run epiCradle jobs for you. You have none, so this machine works alone.{this_machine} Add one in a terminal with `epicradle mesh --help`."
                ),
            );
            return;
        }
        if area.height < 8 {
            return;
        }
        let [local_area, gauge_area, peers_area, roster_area] = area.layout(&Layout::vertical([
            Constraint::Length(4),
            Constraint::Length(1),
            Constraint::Percentage(42),
            Constraint::Fill(1),
        ]));

        let local_summary = self.control_plane.local_capabilities.as_ref().map_or_else(
            || "Loading what this machine can do…".to_owned(),
            |c| {
                format!(
                    "OS/Arch: {}/{} | Slots: {} | Sandbox: {}\nTags: {}",
                    c.os,
                    c.arch,
                    c.max_concurrent_slots,
                    c.sandbox_backend,
                    c.tags.join(", ")
                )
            },
        );
        frame.render_widget(
            Paragraph::new(local_summary)
                .style(Style::new().fg(self.theme.text))
                .wrap(Wrap { trim: false })
                .block(
                    Block::bordered()
                        .title(" Local Crew Mesh Node ")
                        .border_style(self.theme.inactive_border()),
                ),
            local_area,
        );

        if local_area.width >= 36 {
            let link = Rect::new(local_area.right() - 13, local_area.y, 12, 1);
            frame.render_widget(
                Paragraph::new("[Workers ↗]").style(Style::new().fg(self.theme.accent)),
                link,
            );
            self.hitmap
                .push(link, RegionId::InspectorTab(InspectorTab::Swarm));
        }
        let (used_slots, total_slots) =
            self.control_plane
                .mesh_nodes
                .iter()
                .fold((0u32, 0u32), |acc, n| {
                    (
                        acc.0 + n.active_slots,
                        acc.1 + n.capabilities.max_concurrent_slots,
                    )
                });
        let slot_ratio = if total_slots == 0 {
            0.0
        } else {
            (f64::from(used_slots) / f64::from(total_slots)).clamp(0.0, 1.0)
        };
        frame.render_widget(
            LineGauge::default()
                .ratio(slot_ratio)
                .label(format!(
                    "Mesh Slots: {used_slots}/{total_slots} across {} peer(s)",
                    self.control_plane.mesh_nodes.len()
                ))
                .filled_symbol(symbols::line::THICK.horizontal)
                .unfilled_symbol(symbols::line::THICK.horizontal)
                .filled_style(Style::new().fg(self.theme.accent))
                .unfilled_style(Style::new().fg(self.theme.border_dim)),
            gauge_area,
        );

        let visible = usize::from(peers_area.height.saturating_sub(3)).max(1);
        let first = (self.selected_mesh_node + 1).saturating_sub(visible);
        let peer_rows: Vec<Row<'_>> = if self.control_plane.mesh_nodes.is_empty() {
            vec![Row::new([
                "—",
                "solo",
                "—",
                "Register peers via `epicradle mesh node register`",
            ])]
        } else {
            self.control_plane
                .mesh_nodes
                .iter()
                .enumerate()
                .map(|(i, n)| {
                    let st_color = match n.status {
                        NodeStatus::Online => self.theme.ok,
                        NodeStatus::Degraded | NodeStatus::Draining => self.theme.warn,
                        NodeStatus::Offline => self.theme.danger,
                    };
                    let marker = if i == self.selected_mesh_node {
                        "▶ "
                    } else {
                        "  "
                    };
                    Row::new(vec![
                        TableCell::from(format!("{marker}{}", n.slug)),
                        TableCell::from(crate::words::sentence(&crate::words::words(&n.status)))
                            .style(Style::new().fg(st_color)),
                        TableCell::from(crate::words::sentence(&crate::words::words(&n.transport))),
                        TableCell::from(format!(
                            "{}/{} {}",
                            n.active_slots, n.capabilities.max_concurrent_slots, n.endpoint
                        )),
                    ])
                })
                .collect()
        };
        frame.render_widget(
            Table::new(
                peer_rows.into_iter().skip(first),
                [
                    Constraint::Percentage(24),
                    Constraint::Length(10),
                    Constraint::Length(12),
                    Constraint::Fill(1),
                ],
            )
            .header(
                Row::new(vec!["Peer", "Status", "Transport", "Slots / Endpoint"])
                    .style(Style::new().fg(self.theme.accent).bold()),
            )
            .block(
                Block::bordered()
                    .title(format!(
                        " Mesh Peers ({}) ",
                        self.control_plane.mesh_nodes.len()
                    ))
                    .border_style(self.theme.inactive_border()),
            ),
            peers_area,
        );
        for i in (first..self.control_plane.mesh_nodes.len()).take(visible) {
            let y = peers_area.y.saturating_add(2 + (i - first) as u16);
            if y + 1 < peers_area.bottom() {
                self.hitmap.push(
                    Rect::new(peers_area.x + 1, y, peers_area.width.saturating_sub(2), 1),
                    RegionId::MeshNodeRow(i),
                );
            }
        }

        let mut roster_lines = Vec::new();
        if self.control_plane.shared_principals.is_empty() {
            roster_lines.push(
                "Shared Crew: solo local mode (register via `epicradle mesh principal add`)".into(),
            );
        } else {
            let joined: Vec<String> = self
                .control_plane
                .shared_principals
                .iter()
                .map(|p| format!("{} ({})", p.human_id, crate::words::words(&p.role)))
                .collect();
            roster_lines.push(format!("Principals: {}", joined.join(", ")));
        }
        if self.control_plane.channel_bridges.is_empty() {
            roster_lines.push("Channels: none registered (add via `epicradle channel add`)".into());
        } else {
            let ch: Vec<String> = self
                .control_plane
                .channel_bridges
                .iter()
                .map(|b| format!("{} ({}, active={})", b.slug, b.kind.as_str(), b.active))
                .collect();
            roster_lines.push(format!("Channels: {}", ch.join(", ")));
        }
        frame.render_widget(
            Paragraph::new(roster_lines.join("\n"))
                .style(self.theme.muted_style())
                .wrap(Wrap { trim: false })
                .block(
                    Block::bordered()
                        .title(format!(
                            " Shared Crew ({}) & Channels ({}) ",
                            self.control_plane.shared_principals.len(),
                            self.control_plane.channel_bridges.len()
                        ))
                        .border_style(self.theme.inactive_border()),
                ),
            roster_area,
        );
    }

    /// An empty tab says what it is for and which command fills it.
    fn render_empty_tab(&self, frame: &mut Frame<'_>, area: Rect, text: &str) {
        if area.is_empty() {
            return;
        }
        frame.render_widget(
            Paragraph::new(text.to_owned())
                .style(self.theme.muted_style())
                .wrap(Wrap { trim: true }),
            area.inner(ratatui::layout::Margin::new(1, 1)),
        );
    }

    fn render_action_pills_row(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        pills: &[(&str, RegionId, ratatui::style::Color)],
    ) {
        if area.height == 0 {
            return;
        }
        let mut cx = area.x;
        let mut y = area.y;
        for &(label, region, color) in pills {
            let w = label.width() as u16;
            if cx.saturating_add(w) > area.right() {
                y += 1;
                cx = area.x;
            }
            if y >= area.bottom() || w > area.width {
                break;
            }
            let r = Rect::new(cx, y, w, 1);
            self.button(frame, r, label, region, color);
            cx = cx.saturating_add(w + 1);
        }
    }
}
