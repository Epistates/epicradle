//! Workspace controls. Rendering and registration share the same clipped cell rectangle.
use super::{
    Block, BorderType, Buffer, Clear, Command, DragTarget, Frame, InspectorTab, Line, Message,
    Model, PaneId, Phase, Rect, RegionId, Style, Track, cell_rows,
};
use ratatui::{style::Color, widgets::Widget};

struct Button<'a> {
    label: &'a str,
    style: Style,
    hovered: bool,
}

impl Widget for Button<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let style = if self.hovered {
            self.style.reversed().bold()
        } else {
            self.style
        };
        Clear.render(area, buf);
        let line = Line::styled(self.label, style);
        if line.width() < usize::from(area.width) {
            line.centered()
        } else {
            line
        }
        .render(area, buf);
    }
}

impl Model {
    pub(crate) fn button(
        &mut self,
        frame: &mut Frame<'_>,
        rect: Rect,
        label: &str,
        id: RegionId,
        color: Color,
    ) {
        let rect = frame.area().intersection(rect);
        if rect.is_empty() {
            return;
        }
        frame.render_widget(
            Button {
                label,
                style: self.theme.pill_style(color, false),
                hovered: self.hovered == Some(id),
            },
            rect,
        );
        self.hitmap.push(rect, id);
    }

    pub(crate) fn modal_zoom_button(&mut self, frame: &mut Frame<'_>, popup: Rect, offset: u16) {
        if popup.width >= offset + 12 && popup.height > 0 {
            self.button(
                frame,
                Rect::new(popup.right() - offset, popup.y, 6, 1),
                if self.modal_zoom { "Shrink" } else { "Expand" },
                RegionId::ZoomModal,
                self.theme.accent,
            );
        }
    }

    pub(crate) fn modal_controls(&mut self, frame: &mut Frame<'_>, popup: Rect) {
        self.hitmap.push(popup, RegionId::Surface);
        self.modal_zoom_button(frame, popup, 21);
        if popup.width >= 6 && popup.height > 0 {
            self.button(
                frame,
                Rect::new(popup.right() - 4, popup.y, 3, 1),
                " × ",
                RegionId::CloseModal,
                self.theme.secondary,
            );
        }
    }

    pub(super) fn modal_mic(&mut self, frame: &mut Frame<'_>, popup: Rect) {
        if popup.width >= 32 && popup.height > 0 {
            self.button(
                frame,
                Rect::new(popup.right() - 14, popup.y, 9, 1),
                self.mic_label(),
                RegionId::Dictate,
                self.theme.secondary,
            );
        }
    }

    pub(super) fn render_menu(&mut self, frame: &mut Frame<'_>, offset: usize) {
        use RegionId as R;
        let t = self.theme;
        let items = [
            ("Chat", R::Pane(PaneId::Composer)),
            ("Commands", R::OpenPalette),
            ("Resume", R::OpenSessions),
            ("Inbox", R::OpenInbox),
            ("Models", R::OpenModels),
            ("Themes", R::ThemeCycle),
            ("Voice", R::OpenVoice),
            (self.mic_label(), R::Dictate),
            ("Prompts", R::Prompts),
            ("Tools", R::Tools),
            (
                if self.focus_chat { "Split" } else { "Focus" },
                R::FocusChat,
            ),
            ("Rewind", R::ComposerRewind),
            ("Save draft", R::SaveDraft),
            ("New chat", R::ComposerClear),
            (
                if self.shell_drawer_open {
                    "Hide shell"
                } else {
                    "Shell"
                },
                R::ShellDrawerToggle,
            ),
            ("Find", R::Browse),
            ("Copy last", R::CopyLatest),
        ];
        let tabs = InspectorTab::ALL.map(|tab| (tab.title(), R::InspectorTab(tab)));
        let area = frame.area();
        let cols = (area.width.saturating_sub(1) / 13).clamp(1, 3);
        let columns = usize::from(cols);
        let divider = items.len().div_ceil(columns);
        let rows = divider + 1 + tabs.len().div_ceil(columns);
        let popup = Rect::new(
            area.x,
            area.y,
            area.width.min(cols * 16 + 1),
            area.height.min(rows as u16 + 2),
        );
        self.hitmap.clear();
        self.hitmap.push(area, R::ModalBackdrop);
        frame.render_widget(Clear, popup);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title(" ◆ epiCradle ")
            .style(Style::new().bg(t.surface_bg))
            .border_style(t.active_border());
        let inner = block.inner(popup);
        frame.render_widget(block, popup);
        self.modal_controls(frame, popup);
        if inner.is_empty() {
            return;
        }
        let max = rows.saturating_sub(usize::from(inner.height));
        let offset = offset.min(max);
        self.menu_offset = Some(offset);
        let w = (inner.width + 1) / cols;
        if (offset..offset + usize::from(inner.height)).contains(&divider) {
            let rule = Rect::new(inner.x, inner.y + (divider - offset) as u16, inner.width, 1);
            frame.render_widget(
                Line::styled("── Inspector ──", t.muted_style()).centered(),
                rule,
            );
        }
        let actions = items.into_iter().enumerate();
        let sections = tabs
            .into_iter()
            .enumerate()
            .map(|(i, tab)| ((divider + 1) * columns + i, tab));
        for (i, (label, id)) in actions.chain(sections) {
            let Some(row) = (i / columns).checked_sub(offset) else {
                continue;
            };
            if row >= usize::from(inner.height) {
                break;
            }
            let x = inner.x + i as u16 % cols * w;
            let rect = Rect::new(x, inner.y + row as u16, w.saturating_sub(1), 1);
            let color = match id {
                R::InspectorTab(tab) if tab == self.inspector_tab => t.ok,
                R::InspectorTab(_) => t.secondary,
                R::Dictate => t.warn,
                _ => t.accent,
            };
            self.button(frame, rect, label, id, color);
        }
        if max > 0 && popup.width >= 8 {
            for (x, label, down) in [
                (popup.x + 1, " ▲ ", false),
                (popup.right() - 4, " ▼ ", true),
            ] {
                self.button(
                    frame,
                    Rect::new(x, popup.bottom() - 1, 3, 1),
                    label,
                    R::MenuStep(down),
                    t.secondary,
                );
            }
        }
    }

    pub(super) fn menu_input(&mut self, msg: &Message) -> Option<Vec<Command>> {
        let offset = self.menu_offset?;
        let step = match *msg {
            Message::MouseScroll { down, .. } => down,
            Message::ScrollUp => false,
            Message::ScrollDown => true,
            Message::MouseClick { col, row } => match self.hitmap.hit_test(col, row) {
                Some(RegionId::MenuStep(down)) => down,
                Some(RegionId::Surface) | None => return Some(vec![]),
                Some(id) => {
                    self.menu_offset = None;
                    self.hitmap.clear();
                    return Some(match id {
                        RegionId::ModalBackdrop | RegionId::CloseModal => vec![],
                        _ => self.handle_region_click(id, col, row),
                    });
                }
            },
            Message::CancelOrDismiss => {
                self.menu_offset = None;
                self.hitmap.clear();
                return Some(vec![]);
            }
            Message::MouseDrag { .. } | Message::Submit => return Some(vec![]),
            Message::Paste(_)
            | Message::InputChar(_)
            | Message::InputNewline
            | Message::InputBackspace
            | Message::InputDelete
            | Message::CyclePane
            | Message::SelectInspectorTab(_) => {
                self.menu_offset = None;
                self.hitmap.clear();
                return None;
            }
            _ => return None,
        };
        self.menu_offset = Some(if step {
            offset.saturating_add(1)
        } else {
            offset.saturating_sub(1)
        });
        Some(vec![])
    }

    pub(super) fn click_input(&mut self, col: u16, row: u16) {
        self.active_pane = PaneId::Composer;
        let Some(rect) = self.hitmap.rect_of(RegionId::InputText) else {
            return;
        };
        let scroll = self
            .composer_visual_cursor(rect.width)
            .0
            .saturating_sub(rect.height - 1);
        let index = usize::from(scroll) + usize::from(row.saturating_sub(rect.y));
        let mut rows = cell_rows(&self.input, usize::from(rect.width)).skip(index);
        let Some(line) = rows.next() else {
            self.cursor_byte = self.input.len();
            return;
        };
        let start = line.as_ptr() as usize - self.input.as_ptr() as usize;
        let column = usize::from(col.saturating_sub(rect.x));
        let wraps = rows
            .next()
            .is_some_and(|next| next.as_ptr() == line.as_bytes().as_ptr_range().end);
        self.cursor_byte = start + Self::row_offset(line, column, wraps);
    }

    pub(super) fn mic_label(&self) -> &'static str {
        match self.voice.phase {
            Phase::Recording => "End mic",
            Phase::Processing => "Working…",
            _ => "Dictate",
        }
    }

    pub(super) fn highlight_pointer_row(&self, frame: &mut Frame<'_>) {
        use RegionId as R;
        let Some(
            id @ (R::PaletteItem(_)
            | R::SessionItem(_)
            | R::SessionSearchHit(_)
            | R::SlashPopupItem(_)
            | R::InboxCardRow(_)
            | R::CrewmateRow(_)
            | R::MemoryFactRow(_)
            | R::MissionRow(_)
            | R::ScheduleRow(_)
            | R::ArtifactRow(_)
            | R::MeshNodeRow(_)
            | R::BrowseRow(_)
            | R::ProvenanceRow(_)
            | R::AuditRow(_)
            | R::GrantRow(_)),
        ) = self.hovered
        else {
            return;
        };
        if let Some(rect) = self.hitmap.rect_of(id)
            && self.hitmap.hit_test(rect.x, rect.y) == Some(id)
        {
            frame.buffer_mut().set_style(
                rect,
                Style::new().underlined().underline_color(self.theme.hover),
            );
        }
    }
}

/// A one-cell thumb marks the exact position a click on that row would seek to.
struct PositionBar {
    value: usize,
    max: usize,
    accent: Color,
    muted: Color,
}

impl Widget for PositionBar {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let last = usize::from(area.height.saturating_sub(1));
        let thumb = (self.value.min(self.max) * last + self.max / 2) / self.max.max(1);
        for (i, y) in (area.y..area.bottom()).enumerate() {
            let (symbol, color) = if i == thumb {
                ("█", self.accent)
            } else {
                ("│", self.muted)
            };
            buf[(area.x, y)].set_symbol(symbol).set_fg(color);
        }
    }
}

impl Model {
    pub(crate) fn track(&mut self, frame: &mut Frame<'_>, rect: Rect, track: Track, max: usize) {
        let rect = rect.intersection(frame.area());
        if rect.is_empty() {
            return;
        }
        let value = match track {
            Track::Team => self.workers.offset,
            Track::Timeline => max.saturating_sub(self.inspector_scroll),
            Track::Palette => self.palette_state.selected().unwrap_or(0),
            Track::Slash => self.slash_selected,
            Track::Sessions => self.sessions_selected,
            Track::Inspector => self.inspector_scroll,
            Track::Review => self.approval_scroll,
            Track::Inbox => self.inbox_selected,
            Track::InboxDetail => self.inbox_scroll,
        };
        let id = RegionId::Track(track, max);
        let active =
            self.hovered == Some(id) || self.dragging == Some(DragTarget::Scroll(track, max));
        frame.render_widget(
            PositionBar {
                value,
                max,
                accent: if active {
                    self.theme.hover
                } else {
                    self.theme.accent
                },
                muted: self.theme.muted,
            },
            rect,
        );
        self.hitmap.push(rect, id);
    }

    pub(super) fn seek_track(&mut self, track: Track, max: usize, row: u16) {
        let Some(rect) = self.hitmap.rect_of(RegionId::Track(track, max)) else {
            return;
        };
        let last = rect.height.saturating_sub(1);
        let y = usize::from(row.saturating_sub(rect.y).min(last));
        let value = (y * max + usize::from(last) / 2) / usize::from(last.max(1));
        match track {
            Track::Team => self.workers.offset = value,
            Track::Timeline => self.inspector_scroll = max.saturating_sub(value),
            Track::Palette => self.palette_state.select(Some(value)),
            Track::Slash => self.slash_selected = value,
            Track::Sessions => self.sessions_selected = value,
            Track::Inspector => {
                self.active_pane = PaneId::Inspector;
                self.inspector_scroll = value;
            }
            Track::Review => self.approval_scroll = value,
            Track::InboxDetail => self.inbox_scroll = value,
            Track::Inbox => {
                self.inbox_selected = value;
                self.inbox_option_selected = 0;
            }
        }
    }
}

impl Model {
    /// Draw pre-wrapped rows. The file list and the source viewport own separate wheel targets.
    pub(super) fn code_view(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        title: &str,
        rows: Vec<Line<'_>>,
    ) {
        if area.is_empty() {
            return;
        }
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title(Line::styled(
                title,
                Style::new().fg(self.theme.secondary).bold(),
            ))
            .border_style(if self.hovered == Some(RegionId::CodeDetail) {
                self.theme.active_border()
            } else {
                self.theme.inactive_border()
            });
        let inner = block.inner(area);
        let height = usize::from(inner.height);
        let max = rows.len().saturating_sub(height);
        self.inspector_scroll = self.inspector_scroll.min(max);
        let block = if max > 0 && area.width >= 15 {
            block.title_bottom(
                Line::styled(
                    format!(
                        " ↕ {}–{}/{} ",
                        self.inspector_scroll + 1,
                        self.inspector_scroll + height,
                        rows.len()
                    ),
                    self.theme.muted_style(),
                )
                .right_aligned(),
            )
        } else {
            block
        };
        frame.render_widget(block, area);
        self.hitmap.push(area, RegionId::CodeDetail);
        for (y, line) in (inner.y..inner.bottom()).zip(rows.into_iter().skip(self.inspector_scroll))
        {
            frame.render_widget(line, Rect::new(inner.x, y, inner.width, 1));
        }
        if max > 0 && !inner.is_empty() {
            self.track(
                frame,
                Rect::new(inner.right(), inner.y, 1, inner.height),
                Track::Inspector,
                max,
            );
        }
    }
}
