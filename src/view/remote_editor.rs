use std::ops::Range;
use std::time::Duration;

use iced::advanced::text::highlighter::{Format, Highlighter};
use iced::keyboard::{Key, Modifiers, key::Named};
use iced::widget::{
    button, checkbox, column, container, opaque, row, sensor, space, stack, text, text_editor,
};
use iced::{Alignment, Color, Element, Length, Size, border};

use super::{SearchBar, VerticalScrollbar, control, editor, resize};
use crate::editor_caret::{EditorDecorations, with_editor_scroll};
use crate::i18n::{tr, tr_format};
use crate::icons::Icon;
use crate::model::transfers::{TransferAction, TransferManager};
use crate::model::{EditorConfirmation, RemoteEditor, RemoteEditorAction};
use crate::style::{
    Colors, TERMINAL_FONT, UI_FONT, accent, interface_font_size, interface_text, quiet, surface,
};
use crate::{Message, REMOTE_EDITOR_SEARCH, REMOTE_EDITOR_SEARCH_POSITION, REMOTE_EDITOR_TEXT};

// Sensor callbacks run before drawing. Read scroll and match geometry on the next redraw.
const AFTER_DRAW: Duration = Duration::from_millis(1);

pub(super) fn dialog<'a>(
    file: &'a RemoteEditor,
    connected: bool,
    transfers: &'a TransferManager,
    colors: &'static Colors,
) -> Element<'a, Message> {
    resize::dialog(
        file.bounds,
        Size::new(800.0, 550.0),
        Size::new(340.0, 250.0),
        file.fullscreen,
        colors,
        |bounds| Message::RemoteEditor(RemoteEditorAction::Resize(bounds)),
        move |size| panel(file, connected, transfers, size, colors),
    )
}

fn panel<'a>(
    file: &'a RemoteEditor,
    connected: bool,
    transfers: &'a TransferManager,
    size: Size,
    colors: &'static Colors,
) -> Element<'a, Message> {
    const PANEL_PADDING: f32 = 12.0;
    let available = !file.saving() && file.confirmation.is_none();
    let action = |label, action| {
        button(interface_text(label))
            .padding([5, 9])
            .style(quiet)
            .on_press_maybe(action)
    };
    let mut toolbar = row![
        action(
            if file.has_unconfirmed_save() {
                tr("Check save")
            } else {
                tr("Save")
            },
            (available && connected && file.can_save())
                .then_some(Message::RemoteEditor(RemoteEditorAction::Save))
        ),
        action(
            tr("Download"),
            (available && connected).then_some(Message::RemoteEditor(RemoteEditorAction::Download))
        ),
    ];
    if transfers.visible() {
        let waiting = transfers
            .active
            .iter()
            .any(|task| task.conflict().is_some());
        toolbar = toolbar.push(control(
            Icon::Download,
            if waiting {
                colors.validation
            } else {
                colors.tool
            },
            26,
            26,
            available.then_some(Message::Transfer(TransferAction::Open)),
            if waiting {
                tr("Resolve transfer conflicts")
            } else {
                tr("Transfers")
            },
            quiet,
        ));
    }
    if !connected && !file.reconnecting {
        toolbar = toolbar.push(action(
            tr("Reconnect"),
            available.then_some(Message::RemoteEditor(RemoteEditorAction::Reconnect)),
        ));
    }
    let toolbar = toolbar
        .push(space().width(Length::Fill))
        .push(control(
            if file.fullscreen {
                Icon::Restore
            } else {
                Icon::Fullscreen
            },
            colors.tool,
            28,
            26,
            available.then_some(Message::RemoteEditor(RemoteEditorAction::ToggleFullscreen)),
            if file.fullscreen {
                tr("Restore editor size")
            } else {
                tr("Fullscreen editor")
            },
            quiet,
        ))
        .push(control(
            Icon::Close,
            colors.tool,
            28,
            26,
            available.then_some(Message::RemoteEditor(RemoteEditorAction::Close)),
            tr("Close (Esc)"),
            quiet,
        ))
        .align_y(Alignment::Center)
        .spacing(8);
    let body: Element<'_, Message> = if let Some(document) = &file.document {
        let read_only = !file.editable;
        let search = file.search.as_ref();
        let scroll = &document.scroll;
        let decorations = EditorDecorations {
            scroll,
            settings: file.settings,
            line_count: document.content.line_count(),
            target_line: document.location.map(|location| location.line - 1),
            matches: search.map_or(&[][..], |search| search.matches.as_slice()),
            current: search.and_then(|search| search.input.current),
            colors,
        };
        let padding = decorations.padding();
        let text = text_editor(&document.content)
            .id(REMOTE_EDITOR_TEXT)
            .height(Length::Fill)
            .font(TERMINAL_FONT)
            .size(f32::from(file.settings.font_size))
            .line_height(decorations.line_height())
            .wrapping(if file.settings.wrap {
                text::Wrapping::WordOrGlyph
            } else {
                text::Wrapping::None
            })
            .padding(padding)
            .style(move |_, _| text_editor::Style {
                background: colors.terminal.into(),
                border: border::rounded(5).width(1).color(colors.rule),
                placeholder: colors.secondary,
                value: if read_only {
                    Color::TRANSPARENT
                } else {
                    colors.terminal_foreground
                },
                selection: colors.selected,
            })
            .highlight_with::<TextColor>(colors.terminal_foreground, |color, _| Format {
                color: Some(*color),
                font: None,
            })
            .on_action(|action| Message::RemoteEditor(RemoteEditorAction::Text(action)))
            .key_binding(move |key| key_binding(key, file.editable && available));
        let editor = with_editor_scroll(text, file.editable && available, decorations);
        let body = row![
            sensor(editor)
                .delay(AFTER_DRAW)
                .on_show(|_| Message::RemoteEditor(RemoteEditorAction::CenterLocation)),
            Element::new(VerticalScrollbar {
                owner: None,
                position: move || scroll.position(),
                seek: move |fraction| {
                    scroll
                        .seek(fraction)
                        .map(|action| Message::RemoteEditor(RemoteEditorAction::Text(action)))
                },
                focus: Message::RemoteEditor(RemoteEditorAction::FocusText),
                colors,
            }),
        ]
        .height(Length::Fill);
        let mut layers = stack![body].width(Length::Fill).height(Length::Fill);
        if let Some(search) = search {
            // Keep the gutter and scrollbar clear without changing the text viewport.
            let inset = padding.right(20);
            let width = size.width - 2.0 * PANEL_PADDING - inset.x();
            let bar = SearchBar {
                input: &search.input,
                placeholder: tr("Find in file"),
                query_id: REMOTE_EDITOR_SEARCH,
                position_id: REMOTE_EDITOR_SEARCH_POSITION,
                matches: search.matches.len(),
                case_sensitive: file.search_case_sensitive,
                searching: false,
                failed: search.failed,
            }
            .floating(width, colors, |action| {
                Message::RemoteEditor(RemoteEditorAction::Search(action))
            });
            let hit = search
                .input
                .current
                .and_then(|i| search.matches.get(i))
                .copied();
            let bar = sensor(opaque(bar))
                .key((hit, size))
                .delay(AFTER_DRAW)
                .on_show(|size| Message::RemoteEditor(RemoteEditorAction::PositionSearch(size)));
            layers = layers.push(
                container(bar)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .padding(inset)
                    .align_x(Alignment::End)
                    .align_y(if search.at_bottom && hit.is_some() {
                        Alignment::End
                    } else {
                        Alignment::Start
                    }),
            );
        }
        layers.into()
    } else {
        let label = if file.loading() {
            tr("Opening remote file…")
        } else {
            ""
        };
        container(interface_text(label).color(colors.secondary))
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .style(move |_| surface(colors.terminal))
            .into()
    };
    let (status, status_color) = if file.checking_version() {
        (tr("Checking remote file…"), colors.secondary)
    } else if file.saving() && file.has_unconfirmed_save() {
        (tr("Checking previous save…"), colors.secondary)
    } else if file.saving() {
        (tr("Saving to remote…"), colors.secondary)
    } else if file.reconnecting {
        (tr("Reconnecting…"), colors.secondary)
    } else {
        (file.error.as_deref().unwrap_or_default(), colors.error)
    };
    let file_name = container(
        interface_text(file.file_name.as_str())
            .color(colors.secondary)
            .wrapping(text::Wrapping::None),
    )
    .width(Length::Fill)
    .clip(true);
    let mut footer = row![file_name].align_y(Alignment::Center).spacing(8);
    if let Some(document) = &file.document {
        if let Some(location) = document.location {
            footer = footer.push(
                interface_text(tr_format!(
                    "Ln {}, Col {}",
                    "第 {} 行，第 {} 列",
                    location.line,
                    location.column
                ))
                .color(colors.accent)
                .wrapping(text::Wrapping::None),
            );
        }
        let lock: Element<'_, Message> = if file.editable {
            row![
                Icon::Unlock.draw(colors.tool),
                interface_text(tr("Editable")).color(colors.secondary)
            ]
            .spacing(5)
            .align_y(Alignment::Center)
            .into()
        } else {
            button(
                row![
                    Icon::Lock.draw(colors.tool),
                    interface_text(tr("Read-only"))
                ]
                .spacing(5)
                .align_y(Alignment::Center),
            )
            .padding([4, 6])
            .style(quiet)
            .on_press_maybe(available.then_some(Message::RemoteEditor(RemoteEditorAction::Unlock)))
            .into()
        };
        footer = footer
            .push(lock)
            .push(interface_text(document.encoding()).color(colors.secondary));
    }
    let mut content = column![toolbar, body].spacing(8);
    if !status.is_empty() {
        content = content.push(interface_text(status).color(status_color));
    }
    container(content.push(footer))
        .width(size.width)
        .height(size.height)
        .padding(PANEL_PADDING)
        .clip(true)
        .style(move |_| container::Style {
            border: if file.fullscreen {
                border::rounded(0)
            } else {
                border::rounded(10).width(1).color(colors.rule)
            },
            ..surface(colors.panel)
        })
        .into()
}

pub(super) fn confirmation(
    kind: EditorConfirmation,
    can_save: bool,
    colors: &'static Colors,
) -> Element<'static, Message> {
    let (title, detail, accept) = match kind {
        EditorConfirmation::Unlock => (
            tr("Enable editing?"),
            tr("You can edit the file, then save your changes to the server."),
            tr("Enable editing"),
        ),
        EditorConfirmation::Save { .. } => (
            tr("Save to remote?"),
            tr("Apply your changes to the remote file."),
            tr("Save"),
        ),
        EditorConfirmation::Close { .. } => (
            tr("Unsaved changes"),
            tr("Save your changes to the remote file before closing?"),
            tr("Discard"),
        ),
    };
    let closing_editor = matches!(kind, EditorConfirmation::Close { .. });
    let mut actions = row![
        space().width(Length::Fill),
        button(interface_text(tr("Cancel")))
            .padding([7, 10])
            .style(quiet)
            .on_press(Message::RemoteEditor(RemoteEditorAction::Cancel)),
        button(interface_text(accept))
            .padding([7, 10])
            .style(if closing_editor { quiet } else { accent })
            .on_press_maybe(
                (!matches!(kind, EditorConfirmation::Save { .. }) || can_save)
                    .then_some(Message::RemoteEditor(RemoteEditorAction::Confirm)),
            ),
    ]
    .spacing(8);
    if closing_editor {
        actions = actions.push(
            button(interface_text(tr("Save")))
                .padding([7, 10])
                .style(accent)
                .on_press_maybe(
                    can_save.then_some(Message::RemoteEditor(RemoteEditorAction::SaveOnClose)),
                ),
        );
    }
    let mut content = column![interface_text(detail)].spacing(12);
    if let EditorConfirmation::Save { backup } | EditorConfirmation::Close { backup } = kind {
        content = content.push(
            checkbox(backup)
                .label(tr("Back up original file"))
                .font(UI_FONT)
                .text_size(interface_font_size())
                .size(14)
                .on_toggle(|backup| {
                    Message::RemoteEditor(RemoteEditorAction::BackupOriginal(backup))
                }),
        );
    }
    editor::dialog(
        title,
        content.push(actions),
        380,
        Message::RemoteEditor(RemoteEditorAction::Cancel),
        colors,
    )
}

fn key_binding(
    key: text_editor::KeyPress,
    editable: bool,
) -> Option<text_editor::Binding<Message>> {
    use text_editor::{Binding, Status};
    if !matches!(key.status, Status::Focused { .. }) {
        return None;
    }
    if editable
        && key.key.as_ref() == Key::Named(Named::Tab)
        && (key.modifiers - Modifiers::SHIFT).is_empty()
    {
        let edit = if key.modifiers.shift() {
            text_editor::Edit::Unindent
        } else {
            text_editor::Edit::Indent
        };
        return Some(Binding::Custom(Message::RemoteEditor(
            RemoteEditorAction::Text(text_editor::Action::Edit(edit)),
        )));
    }
    if key.modifiers == Modifiers::CTRL && key.key.to_latin(key.physical_key) == Some('f') {
        return Some(Binding::Custom(Message::RemoteEditor(
            RemoteEditorAction::OpenSearch {
                use_selection: true,
            },
        )));
    }
    if editable && key.modifiers.command() && !key.modifiers.alt() {
        let letter = key.key.to_latin(key.physical_key);
        match letter {
            Some('s') => {
                return Some(Binding::Custom(Message::RemoteEditor(
                    RemoteEditorAction::Save,
                )));
            }
            Some('z' | 'y') => {
                let redo = key.modifiers.shift() || letter == Some('y');
                let action = if redo {
                    RemoteEditorAction::Redo
                } else {
                    RemoteEditorAction::Undo
                };
                return Some(Binding::Custom(Message::RemoteEditor(action)));
            }
            _ => {}
        }
    }
    let binding = Binding::from_key_press(key)?;
    (editable
        || matches!(
            binding,
            Binding::Copy | Binding::Move(_) | Binding::Select(_) | Binding::SelectAll
        ))
    .then_some(binding)
}

// Iced uses the same style color for text and the insertion caret. Assign glyph colors
// explicitly so hiding the read-only caret keeps both the text and selection visible.
struct TextColor {
    color: Color,
    line: usize,
}

impl Highlighter for TextColor {
    type Settings = Color;
    type Highlight = Color;
    type Iterator<'a> = std::iter::Once<(Range<usize>, Color)>;

    fn new(color: &Color) -> Self {
        Self {
            color: *color,
            line: 0,
        }
    }

    fn update(&mut self, color: &Color) {
        self.color = *color;
        self.line = 0;
    }

    fn change_line(&mut self, line: usize) {
        self.line = self.line.min(line);
    }

    fn highlight_line(&mut self, line: &str) -> Self::Iterator<'_> {
        self.line += 1;
        std::iter::once((0..line.len(), self.color))
    }

    fn current_line(&self) -> usize {
        self.line
    }
}
