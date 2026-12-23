use crate::backend::{ExportFormat, RedisValuePayload};
use crate::export_flow::ExportPayload;
use dbgate_core::{format_row_json, format_row_tsv};
use gpui::*;
use gpui_component::{
    Disableable, Sizable,
    button::Button,
    h_flex,
    menu::{DropdownMenu, PopupMenuItem},
};

#[derive(Clone, Copy)]
pub(super) enum Action {
    Cell,
    RowJson,
    RowTsv,
    Copy(ExportFormat),
    Save(ExportFormat),
}

pub(super) fn menus<T: 'static>(
    cx: &Context<T>,
    disabled: bool,
    selection: bool,
    sql: bool,
    run: fn(&mut T, Action, &mut Window, &mut Context<T>),
) -> AnyElement {
    let owner = cx.weak_entity();
    h_flex()
        .gap_1()
        .children([true, false].map(|copy| {
            let owner = owner.clone();
            Button::new(if copy { "copy-data" } else { "save-data" })
                .small()
                .disabled(disabled)
                .label(if copy {
                    tr!("복사 ▾", "Copy ▾")
                } else {
                    tr!("내보내기 ▾", "Export ▾")
                })
                .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                    let item = |label: &'static str, action| {
                        let owner = owner.clone();
                        PopupMenuItem::new(label).on_click(move |_, window, cx| {
                            let _ = owner.update(cx, |view, cx| run(view, action, window, cx));
                        })
                    };
                    if copy && selection {
                        menu = menu
                            .item(item(tr!("선택한 셀", "Selected cell"), Action::Cell))
                            .item(item(
                                tr!("선택한 행 (TSV)", "Selected row (TSV)"),
                                Action::RowTsv,
                            ))
                            .item(item(
                                tr!("선택한 행 (JSON)", "Selected row (JSON)"),
                                Action::RowJson,
                            ))
                            .separator();
                    }
                    for format in [
                        ExportFormat::Csv,
                        ExportFormat::Tsv,
                        ExportFormat::Json,
                        ExportFormat::Markdown,
                        ExportFormat::SqlInsert,
                    ] {
                        if !sql && format == ExportFormat::SqlInsert {
                            continue;
                        }
                        menu = menu.item(item(
                            format.label(),
                            if copy {
                                Action::Copy(format)
                            } else {
                                Action::Save(format)
                            },
                        ));
                    }
                    menu
                })
        }))
        .into_any_element()
}

pub(super) fn selected(
    action: Action,
    columns: &[String],
    row: &[Option<String>],
    col: usize,
) -> String {
    match action {
        Action::Cell => row
            .get(col)
            .and_then(|v| v.clone())
            .unwrap_or_else(|| "NULL".into()),
        Action::RowJson => format_row_json(columns, row),
        Action::RowTsv => format_row_tsv(row),
        _ => unreachable!(),
    }
}

pub(super) fn redis_rows(
    payload: &RedisValuePayload,
) -> Option<(Vec<String>, Vec<Vec<Option<String>>>)> {
    use RedisValuePayload::*;
    let (names, rows) = match payload {
        String {
            value,
            is_binary: false,
        } => (vec!["value"], vec![vec![Some(value.clone())]]),
        Hash(entries) | ZSet(entries) | Stream(entries) => {
            let names = match payload {
                Hash(_) => vec!["field", "value"],
                ZSet(_) => vec!["member", "score"],
                _ => vec!["id", "value"],
            };
            (
                names,
                entries
                    .iter()
                    .map(|(a, b)| vec![Some(a.clone()), Some(b.clone())])
                    .collect(),
            )
        }
        List(values) => (
            vec!["index", "value"],
            values
                .iter()
                .enumerate()
                .map(|(i, v)| vec![Some(i.to_string()), Some(v.clone())])
                .collect(),
        ),
        Set(values) => (
            vec!["member"],
            values.iter().map(|v| vec![Some(v.clone())]).collect(),
        ),
        _ => return None,
    };
    Some((names.into_iter().map(str::to_owned).collect(), rows))
}

pub(super) fn redis_export(
    columns: &[String],
    rows: &[Vec<Option<String>>],
    format: ExportFormat,
) -> ExportPayload {
    ExportPayload {
        default_filename: dbgate_core::build_export_filename("redis_result", format.extension()),
        extension: format.extension(),
        filter_label: format.label(),
        content: dbgate_core::export_rows(columns, rows, format, None),
    }
}

#[cfg(test)]
mod tests {
    use super::{ExportFormat, RedisValuePayload, redis_export, redis_rows};

    #[test]
    fn redis_export_preserves_member_order_and_escapes_csv() {
        let data = RedisValuePayload::ZSet(vec![("New, York".into(), "2.1".into())]);
        let (columns, rows) = redis_rows(&data).unwrap();
        let csv = redis_export(&columns, &rows, ExportFormat::Csv);
        assert!(csv.content.contains("member,score"));
        assert!(csv.content.contains("\"New, York\",2.1"));
        assert!(
            redis_rows(&RedisValuePayload::String {
                value: "preview".into(),
                is_binary: true
            })
            .is_none()
        );
    }
}
