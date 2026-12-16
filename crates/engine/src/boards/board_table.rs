// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Board tables: a frame of row frames holding cell frames with text, all ordinary auto layout
//! layers. Every cell is fixed at its column's width, and the rows and the table hug their cells,
//! so a cell that wraps more text makes its row taller. Each row but the last draws a line under
//! itself and the column lines are thin rectangles over the table on the columns' borders (they
//! are rebuilt after every edit, like the first row's header tint). A table saved when its cells
//! filled their rows in equal shares keeps that look until it is resized or edited, which fixes
//! each column at the width it had.
//!
//! Resizing (measured in the reference whiteboard app, 2026-11-09, #2172 and #2176): a table never scales its
//! text, rows or columns in proportion. A size change goes into the columns and rows
//! ([`settle_resize`]): a side edge grows the last column, the bottom or top edge the last row,
//! and a corner drag shares the change equally over every column and row; the table keeps hugging
//! them. Dragging the border between two columns of the selected table sizes the column on its
//! left, and the table grows or shrinks with it. A cell is at least [`MIN_CELL`] (40; the reference's
//! floor is about 52) wide and tall, and a row is never shorter than its wrapped text.
//! Dragging the border between two rows sizes the row above it in the same way: the row keeps at
//! least that height and still grows with its text.
//!
//! A cell clicked in the selected table is the active cell, which the board colours apply to; it
//! is a tool state, not the selection, so a cell can't be moved or deleted out of its table. Every
//! cell is as tall as its row ([`settle_cells`]), so a cell's colour reaches the row's line.

use std::collections::BTreeSet;

use lantern_fig_color::{Color, Paint};
use lantern_fig_doc::{
    AutoLayout, BoardItem, Constraints, Document, HConstraint, LayoutMode, Node, NodeId, NodeKind, Sizing, StrokeAlign, TextAlignH, VConstraint,
};
use lantern_fig_geom::{Affine, Point};
use serde_json::{Value, json};

use crate::board::{INK, add_text, require};
use crate::cmd::CommandSpec;
use crate::params::{get, id, num, num_or, opt_index, req_string};
use crate::tools::{Gesture, PointerEvent, within_slop};
use crate::{EngineError, Result, Session, bad, spec, textedit};

/// The most rows and columns a table has.
pub const MAX_ROWS: usize = 50;
pub const MAX_COLUMNS: usize = 20;
/// A new column's width, and a cell's height before its text is measured.
const CELL_W: f64 = 160.0;
const CELL_H: f64 = 40.0;
/// The least a cell is wide or tall (FigJam's is about 52).
pub(crate) const MIN_CELL: f64 = CELL_H;
/// The most a resize may ask one row to be tall or one column to be wide.
const MAX_CELL: f64 = 100_000.0;
/// How near a column or row border (screen pixels) a press takes it.
const BORDER_PX: f64 = 4.0;
/// Room around a cell's text: [top, right, bottom, left].
const CELL_PAD: [f64; 4] = [10.0, 12.0, 10.0, 12.0];
const TEXT_SIZE: f64 = 14.0;
const LINE_W: f64 = 1.0;
const GRID: Color = Color::from_rgb8_const(0xCF, 0xCB, 0xC4);
const HEADER: Color = Color::from_rgb8_const(0xF1, 0xEF, 0xEB);
const ALT_ROW: Color = Color::from_rgb8_const(0xF8, 0xF7, 0xF5);
const ALT_KEY: &str = "table.alternating";
const MERGED_INTO_KEY: &str = "table.mergedInto";

pub fn specs() -> Vec<CommandSpec> {
    vec![
        spec!(
            "board.table",
            "Table",
            "{rows?, columns? (default 3 × 3, or the size of `cells`; at most 50 × 20), cells? ([[text…]…] row by row), x?, y? (its top-left on the page; default centred in the view)} → {id, rows, columns, cells: [[text id…]…]}",
            true,
            table_cmd
        ),
        spec!(
            "board.tableEdit",
            "Edit table",
            "{id? (a table or a layer in one; default the selection), action: addRow|addColumn|removeRow|removeColumn|resizeColumn|resizeRow, index? (where the new one goes, which one goes or which one is sized; default the last), size? (resizeColumn: the column's width, and the table grows or shrinks with it; resizeRow: the row's least height, and it still grows with its text)} → {id, rows, columns, cells}",
            true,
            edit_cmd
        ),
        spec!(
            "table.create",
            "Insert table",
            "{rows?, columns? (default 3 × 3, or the size of `cells`/`tsv`; at most 50 × 20), cells? ([[text…]…]), tsv? (TSV or CSV text), alternatingFills? (bool), x?, y?} → {id, rows, columns, cells: [[text id…]…]}",
            true,
            design_table_cmd
        ),
        spec!(
            "table.edit",
            "Edit table",
            "{id? (a table or a layer in one; default the selection), action: addRow|addColumn|removeRow|removeColumn|resizeColumn|resizeRow|toggleAlternating|pasteTsv, index?, size?, tsv?} → {id, rows, columns, cells}",
            true,
            design_edit_cmd
        ),
        spec!(
            "table.mergeCells",
            "Merge table cells",
            "{id? (a table or a layer in one; default the selection), startRow, startCol, endRow, endCol} → {id, mergedCell, colSpan, rowSpan}",
            true,
            merge_cells_cmd
        ),
        spec!(
            "table.splitCell",
            "Split table cell",
            "{id? (a table or a layer in one; default the selection), row, col} → {id, rows, columns, cells}",
            true,
            split_cell_cmd
        ),
    ]
}

/// Cells copied from a spreadsheet, as `board.table`'s `cells`: the clipboard holds them as text,
/// a row per line and a tab between cells, a cell holding a tab, a line break or a quote quoted
/// (`""` for a quote). At most [`MAX_ROWS`] × [`MAX_COLUMNS`] are kept; the flag says whether
/// there were more. `None` for text without a tab, or with one cell per row (other text: it
/// pastes as text).
pub fn spreadsheet_cells(text: &str) -> Option<(Vec<Vec<String>>, bool)> {
    if !text.contains('\t') {
        return None;
    }
    // A spreadsheet ends its copy with a line break: no empty row after the last.
    let text = text.strip_suffix("\r\n").or_else(|| text.strip_suffix(['\n', '\r'])).unwrap_or(text);
    let (mut rows, mut row, mut cell) = (Vec::new(), Vec::new(), String::new());
    let (mut quoted, mut cell_start) = (false, true);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    cell.push('"');
                }
                '"' => quoted = false,
                c => cell.push(c),
            }
            continue;
        }
        match c {
            '"' if cell_start => quoted = true,
            '\t' => row.push(std::mem::take(&mut cell)),
            '\r' if chars.peek() == Some(&'\n') => continue,
            '\n' | '\r' => {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
            }
            c => cell.push(c),
        }
        cell_start = matches!(c, '\t' | '\n' | '\r');
    }
    row.push(cell);
    rows.push(row);
    if !rows.iter().any(|r| r.len() > 1) {
        return None;
    }
    let more = rows.len() > MAX_ROWS || rows.iter().any(|r| r.len() > MAX_COLUMNS);
    rows.truncate(MAX_ROWS);
    for r in &mut rows {
        r.truncate(MAX_COLUMNS);
    }
    Some((rows, more))
}

/// A count from 1 to `max` (`default` when missing).
fn count(cmd: &str, p: &Value, key: &str, default: usize, max: usize) -> Result<usize> {
    match num(p, key) {
        None if get(p, key).is_none() => Ok(default),
        Some(v) if v.fract() == 0.0 && (1.0..=max as f64).contains(&v) => Ok(v as usize),
        _ => Err(bad(cmd, format!("`{key}` is a whole number from 1 to {max}"))),
    }
}

/// A frame for the table at `index` in `parent`, made by `f`.
fn frame(doc: &mut Document, parent: NodeId, index: Option<usize>, name: &str, size: (f64, f64), f: impl FnOnce(&mut Node)) -> Result<NodeId> {
    let id = doc.alloc_id();
    let mut n = Node::new(id, NodeKind::Frame, name, size.0, size.1);
    n.fills.clear();
    n.clip = false;
    f(&mut n);
    doc.insert(n, parent, index)?;
    Ok(id)
}

fn make_cell(doc: &mut Document, row: NodeId, index: Option<usize>, width: f64, text: &str) -> Result<NodeId> {
    let cell = frame(doc, row, index, "Cell", (width, CELL_H), |n| {
        n.layout = Some(AutoLayout { mode: LayoutMode::Vertical, gap: 0.0, padding: CELL_PAD, ..AutoLayout::default() });
        n.child_layout.sizing_h = Sizing::Fixed;
        n.child_layout.sizing_v = Sizing::Hug;
        n.child_layout.min_h = Some(CELL_H);
        n.child_layout.min_w = Some(MIN_CELL);
    })?;
    add_text(doc, cell, text, TEXT_SIZE, INK, TextAlignH::Left, (width - CELL_PAD[1] - CELL_PAD[3]).max(1.0))?;
    Ok(cell)
}

/// A row of `texts` in columns of `widths` (as many).
fn make_row(doc: &mut Document, table: NodeId, index: Option<usize>, widths: &[f64], texts: &[&str]) -> Result<NodeId> {
    let row = frame(doc, table, index, "Row", (widths.iter().sum(), CELL_H), |n| {
        n.layout = Some(AutoLayout { mode: LayoutMode::Horizontal, gap: 0.0, padding: [0.0; 4], ..AutoLayout::default() });
        n.child_layout.sizing_h = Sizing::Hug;
        n.child_layout.sizing_v = Sizing::Hug;
        n.stroke.weight = LINE_W;
        n.stroke.align = StrokeAlign::Inside;
        n.stroke.sides = Some([0.0, 0.0, LINE_W, 0.0]);
    })?;
    for (w, t) in widths.iter().zip(texts) {
        make_cell(doc, row, None, *w, t)?;
    }
    Ok(row)
}

/// A table of `texts` (rows of cell texts, all as long) at `at` on `parent`.
pub(crate) fn make_table(doc: &mut Document, parent: NodeId, at: (f64, f64), texts: &[Vec<&str>]) -> Result<NodeId> {
    let columns = texts.first().map_or(1, Vec::len).max(1);
    let w = CELL_W * columns as f64;
    let table = frame(doc, parent, None, "Table", (w, CELL_H * texts.len() as f64), |n| {
        n.transform = Affine::translate(at);
        n.fills = vec![Paint::solid(Color::WHITE)];
        n.strokes = vec![Paint::solid(GRID)];
        n.stroke.weight = LINE_W;
        n.stroke.align = StrokeAlign::Inside;
        n.corners.radii = [4.0; 4];
        n.clip = true;
        // The outline draws over the rows' edges rather than taking room from them.
        n.layout = Some(AutoLayout { mode: LayoutMode::Vertical, gap: 0.0, padding: [0.0; 4], strokes_included: false, ..AutoLayout::default() });
        n.child_layout.sizing_h = Sizing::Hug;
        n.child_layout.sizing_v = Sizing::Hug;
        n.board = Some(BoardItem::Table);
    })?;
    let widths = vec![CELL_W; columns];
    for row in texts {
        make_row(doc, table, None, &widths, row)?;
    }
    restyle(doc, table)?;
    Ok(table)
}

/// Table `table`'s rows (its laid-out children) and column lines (the others).
fn parts(doc: &Document, table: NodeId) -> (Vec<NodeId>, Vec<NodeId>) {
    let kids = doc.node(table).map(|n| n.children.clone()).unwrap_or_default();
    kids.into_iter().partition(|c| doc.node(*c).is_some_and(|n| !n.child_layout.absolute))
}

fn cells(doc: &Document, row: NodeId) -> Vec<NodeId> {
    doc.node(row).map(|n| n.children.clone()).unwrap_or_default()
}

/// The first row tinted, optional alternating row fills, a line under every row but the last, and
/// the column lines over it all.
fn restyle(doc: &mut Document, table: NodeId) -> Result<()> {
    let (rows, lines) = parts(doc, table);
    let alternating = doc.node(table).is_some_and(|n| n.plugin_data.get(ALT_KEY).is_some_and(|v| v == "1"));
    for l in lines {
        doc.remove(l)?;
    }
    let last = rows.len().saturating_sub(1);
    for (i, r) in rows.iter().enumerate() {
        let n = doc.get_mut(*r)?;
        n.fills = if i == 0 {
            vec![Paint::solid(HEADER)]
        } else if alternating && i % 2 == 1 {
            vec![Paint::solid(ALT_ROW)]
        } else {
            Vec::new()
        };
        n.strokes = if i < last { vec![Paint::solid(GRID)] } else { Vec::new() };
    }
    let columns = rows.first().map_or(0, |r| cells(doc, *r).len());
    let h = doc.get(table)?.height;
    for _ in 1..columns {
        let id = doc.alloc_id();
        let mut n = Node::new(id, NodeKind::Rectangle, "Column line", LINE_W, h);
        n.fills = vec![Paint::solid(GRID)];
        n.child_layout.absolute = true;
        n.locked = true;
        doc.insert(n, table, None)?;
    }
    place_lines(doc, table);
    Ok(())
}

/// Whether `cell` was absorbed into a merged anchor cell.
fn is_merged_slave(doc: &Document, cell: NodeId) -> bool {
    doc.node(cell).is_some_and(|n| n.plugin_data.contains_key(MERGED_INTO_KEY))
}

/// Each column's width, using the first unmerged 1-column cell in each column (falling back to
/// [`CELL_W`] when every row in a column is part of a horizontal merge).
fn column_widths(doc: &Document, rows: &[NodeId]) -> Vec<f64> {
    let cols = rows.first().map_or(0, |r| cells(doc, *r).len());
    (0..cols)
        .map(|col| {
            rows.iter()
                .filter_map(|r| cells(doc, *r).get(col).copied())
                .filter_map(|c| doc.node(c))
                .find(|n| !n.plugin_data.contains_key(MERGED_INTO_KEY) && n.child_layout.grid_column_span <= 1)
                .map_or(CELL_W, |n| n.width)
        })
        .collect()
}

/// The column lines on the borders between the columns. They stay put when the table's size
/// changes: only the columns' widths move them.
fn place_lines(doc: &mut Document, table: NodeId) {
    let (rows, lines) = parts(doc, table);
    let mut x = 0.0;
    for (line, w) in lines.into_iter().zip(column_widths(doc, &rows)) {
        x += w;
        if let Some(n) = doc.node_mut(line) {
            n.transform = Affine::translate((x - LINE_W / 2.0, 0.0));
            n.constraints = Constraints { horizontal: HConstraint::Left, vertical: VConstraint::TopBottom };
        }
    }
}

/// `table`'s columns at `widths` (each kept from [`MIN_CELL`] to [`MAX_CELL`]): every unmerged cell
/// fixed at its column's width, merged anchor cells spanning their columns, absorbed cells collapsed,
/// and the rows and the table hugging them.
fn set_columns(doc: &mut Document, table: NodeId, widths: &[f64]) {
    let widths: Vec<f64> = widths.iter().map(|w| if w.is_nan() { MIN_CELL } else { w.clamp(MIN_CELL, MAX_CELL) }).collect();
    let total: f64 = widths.iter().sum();
    let (rows, _) = parts(doc, table);
    for row in rows {
        for (col_idx, cell) in cells(doc, row).into_iter().enumerate() {
            let Some(c) = doc.node_mut(cell) else { continue };
            if c.plugin_data.contains_key(MERGED_INTO_KEY) {
                c.width = 0.0;
                c.child_layout.min_w = Some(0.0);
                c.child_layout.sizing_h = Sizing::Fixed;
            } else {
                let span = (c.child_layout.grid_column_span as usize).max(1);
                let end = (col_idx + span).min(widths.len());
                let w: f64 = widths.get(col_idx..end).map_or(MIN_CELL, |s| s.iter().sum());
                c.width = w;
                c.child_layout.min_w = Some(MIN_CELL);
                c.child_layout.sizing_h = Sizing::Fixed;
            }
        }
        if let Some(r) = doc.node_mut(row) {
            r.width = total;
            r.child_layout.sizing_h = Sizing::Hug;
        }
    }
    if let Some(t) = doc.node_mut(table) {
        t.width = total;
        t.child_layout.sizing_h = Sizing::Hug;
    }
    place_lines(doc, table);
}

/// `table` with column `index` `size` wide; the table grows or shrinks with it.
fn resize_column(doc: &mut Document, table: NodeId, index: usize, size: f64) -> Result<()> {
    let mut widths = column_widths(doc, &parts(doc, table).0);
    *widths.get_mut(index).ok_or_else(|| bad("board.tableEdit", "`index` isn't a column of the table"))? = size;
    set_columns(doc, table, &widths);
    Ok(())
}

/// Each row's height (the line under it included).
fn row_heights(doc: &Document, rows: &[NodeId]) -> Vec<f64> {
    rows.iter().filter_map(|r| doc.node(*r)).map(|n| n.height).collect()
}

/// `table` with row `index` at least `size` tall (the line under it included); it still grows with
/// its text.
fn resize_row(doc: &mut Document, table: NodeId, index: usize, size: f64) -> Result<()> {
    let row = *parts(doc, table).0.get(index).ok_or_else(|| bad("board.tableEdit", "`index` isn't a row of the table"))?;
    let line = if doc.get(row)?.strokes.is_empty() { 0.0 } else { LINE_W };
    let min_h = (size - line).clamp(MIN_CELL, MAX_CELL);
    for cell in cells(doc, row) {
        doc.get_mut(cell)?.child_layout.min_h = Some(min_h);
    }
    Ok(())
}

/// Each cell's text layer, row by row (null for a cell without one).
fn cell_texts(doc: &Document, table: NodeId) -> Value {
    let text = |cell: NodeId| {
        doc.node(cell).and_then(|n| n.children.iter().copied().find(|c| doc.node(*c).is_some_and(|k| matches!(k.kind, NodeKind::Text(_)))))
    };
    let (rows, _) = parts(doc, table);
    Value::Array(rows.iter().map(|r| Value::Array(cells(doc, *r).into_iter().map(|c| json!(text(c))).collect())).collect())
}

fn answer(doc: &Document, table: NodeId) -> Value {
    let (rows, _) = parts(doc, table);
    let columns = rows.first().map_or(0, |r| cells(doc, *r).len());
    json!({"id": table, "rows": rows.len(), "columns": columns, "cells": cell_texts(doc, table)})
}

fn table_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "board.table";
    require(s, cmd)?;
    let given: Vec<Vec<String>> = match get(p, "cells") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(rows)) => rows
            .iter()
            .map(|r| match r {
                Value::Array(c) => c.iter().map(|t| t.as_str().map(str::to_string).ok_or_else(|| bad(cmd, "`cells` holds text"))).collect(),
                _ => Err(bad(cmd, "`cells` is a list of rows, each a list of texts")),
            })
            .collect::<Result<_>>()?,
        Some(_) => return Err(bad(cmd, "`cells` is a list of rows, each a list of texts")),
    };
    let widest = given.iter().map(Vec::len).max().unwrap_or(0);
    let rows = count(cmd, p, "rows", if given.is_empty() { 3 } else { given.len() }, MAX_ROWS)?;
    let columns = count(cmd, p, "columns", if widest == 0 { 3 } else { widest }, MAX_COLUMNS)?;
    if given.len() > rows || widest > columns {
        return Err(bad(cmd, format!("`cells` doesn't fit in {rows} × {columns}")));
    }
    let texts: Vec<Vec<&str>> =
        (0..rows).map(|r| (0..columns).map(|c| given.get(r).and_then(|row| row.get(c)).map_or("", String::as_str)).collect()).collect();
    let (w, h) = (CELL_W * columns as f64, CELL_H * rows as f64);
    let view = &s.ds()?.view;
    let at = (num_or(p, "x", view.cx - w / 2.0), num_or(p, "y", view.cy - h / 2.0));
    if !(at.0.is_finite() && at.1.is_finite()) {
        return Err(bad(cmd, "`x` and `y` are finite numbers"));
    }
    let page = s.page()?;
    let doc = s.doc_mut()?;
    let table = make_table(doc, page, at, &texts)?;
    let out = answer(doc, table);
    s.set_selection(vec![table]);
    Ok(out)
}

/// A table resized (the resize leaves it at a fixed width or height): the change goes into its
/// columns and rows, as in the reference, and the table hugs them again. A side edge (or a width set by
/// command) grows or shrinks the last column, a bottom or top edge (or a height) the last row; a
/// drag that changed both axes shares the change equally over every column and row. A column or
/// row never gets smaller than [`MIN_CELL`], nor a row than its text (the table hugs it). A table
/// already hugging (a peer's synced edit, a second pass) is left alone, so the change is made once.
pub(crate) fn settle_resize(doc: &mut Document, before: &Document, touched: &BTreeSet<NodeId>) {
    let tables: BTreeSet<NodeId> = touched.iter().filter_map(|id| table_of(doc, *id)).collect();
    for table in tables {
        let (Some(now), Some(was)) = (doc.node(table), before.node(table)) else { continue };
        let (dw, dh) = (now.width - was.width, now.height - was.height);
        // A NaN size is a change too: it gets a real size back.
        let changed = |d: f64| d.is_nan() || d.abs() > 1e-6;
        let both = dw.is_finite() && dh.is_finite() && changed(dw) && changed(dh);
        let (wide, tall) = (now.child_layout.sizing_h == Sizing::Fixed && changed(dw), now.child_layout.sizing_v == Sizing::Fixed);
        if wide {
            settle_width(doc, before, table, dw, both);
        }
        if tall {
            settle_height(doc, before, table, dh, both);
        }
    }
}

/// [`settle_resize`]'s width change `dw`: into the last column, or shared by all of them (`both`).
fn settle_width(doc: &mut Document, before: &Document, table: NodeId, dw: f64, both: bool) {
    let (rows, _) = parts(doc, table);
    let mut widths = column_widths(before, &parts(before, table).0);
    if widths.len() != rows.first().map_or(0, |r| cells(doc, *r).len()) {
        widths = column_widths(doc, &rows);
    }
    if dw.is_finite() && !widths.is_empty() {
        if both {
            let share = dw / widths.len() as f64;
            widths.iter_mut().for_each(|w| *w += share);
        } else if let Some(last) = widths.last_mut() {
            *last += dw;
        }
    }
    set_columns(doc, table, &widths);
}

/// [`settle_resize`]'s height change `dh`: into the last row, or shared by all of them (`both`).
fn settle_height(doc: &mut Document, before: &Document, table: NodeId, dh: f64, both: bool) {
    let (rows, _) = parts(doc, table);
    if dh.is_finite() && dh.abs() > 1e-6 && !rows.is_empty() {
        let targets: Vec<NodeId> = if both { rows.clone() } else { rows.last().copied().into_iter().collect() };
        let share = dh / targets.len() as f64;
        for row in targets {
            let base = row_content(before, row).or_else(|| row_content(doc, row)).unwrap_or(CELL_H);
            let min_h = (base + share).clamp(MIN_CELL, MAX_CELL);
            for cell in cells(doc, row) {
                if let Some(c) = doc.node_mut(cell) {
                    c.child_layout.min_h = Some(min_h);
                }
            }
        }
    }
    if let Some(t) = doc.node_mut(table) {
        t.child_layout.sizing_v = Sizing::Hug;
    }
}

/// How tall a row's cells are: the row's height less the line under it.
fn row_content(doc: &Document, row: NodeId) -> Option<f64> {
    cells(doc, row).into_iter().filter_map(|c| doc.node(c).map(|n| n.height)).reduce(f64::max)
}

/// The table `id` is or is in.
fn table_of(doc: &Document, id: NodeId) -> Option<NodeId> {
    std::iter::once(id).chain(doc.ancestors(id)).find(|a| doc.node(*a).is_some_and(|n| n.board == Some(BoardItem::Table)))
}

fn edit_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "board.tableEdit";
    require(s, cmd)?;
    let target = id(p, "id").or_else(|| s.selection().first().copied()).ok_or_else(|| EngineError::Disabled(cmd.into(), "select a table".into()))?;
    let doc = s.doc()?;
    doc.get(target)?;
    let table = table_of(doc, target).ok_or_else(|| bad(cmd, "that isn't a table"))?;
    let action = req_string(cmd, p, "action")?;
    let index = opt_index(cmd, p, "index")?;
    let (rows, _) = parts(doc, table);
    let columns = rows.first().map_or(0, |r| cells(doc, *r).len()).max(1);
    // Kept through the edit: a table saved with equal shares gets them as its widths.
    let mut widths = column_widths(doc, &rows);
    let doc = s.doc_mut()?;
    // `n` things: `index` (default `last`) must be at most `end`.
    let at = |end: usize, last: usize| match index {
        Some(i) if i > end => Err(bad(cmd, format!("`index` is from 0 to {end}"))),
        Some(i) => Ok(i),
        None => Ok(last),
    };
    match action.as_str() {
        "addRow" => {
            if rows.len() >= MAX_ROWS {
                return Err(bad(cmd, format!("a table has at most {MAX_ROWS} rows")));
            }
            let i = at(rows.len(), rows.len())?;
            // Rows come before the column lines among the table's layers.
            let child = rows.get(i).or(rows.last()).and_then(|r| doc.node(table).and_then(|t| t.children.iter().position(|c| c == r)));
            let child = child.map(|c| if i >= rows.len() { c + 1 } else { c });
            make_row(doc, table, child, &widths, &vec![""; widths.len()])?;
        }
        "removeRow" => {
            if rows.len() <= 1 {
                return Err(bad(cmd, "a table keeps at least one row"));
            }
            let i = at(rows.len() - 1, rows.len() - 1)?;
            if let Some(r) = rows.get(i) {
                doc.remove(*r)?;
            }
        }
        "addColumn" => {
            if columns >= MAX_COLUMNS {
                return Err(bad(cmd, format!("a table has at most {MAX_COLUMNS} columns")));
            }
            let i = at(columns, columns)?;
            for r in &rows {
                make_cell(doc, *r, Some(i), CELL_W, "")?;
            }
            widths.insert(i.min(widths.len()), CELL_W);
        }
        "removeColumn" => {
            if columns <= 1 {
                return Err(bad(cmd, "a table keeps at least one column"));
            }
            let i = at(columns - 1, columns - 1)?;
            for r in &rows {
                if let Some(c) = cells(doc, *r).get(i) {
                    doc.remove(*c)?;
                }
            }
            if i < widths.len() {
                widths.remove(i);
            }
        }
        "resizeColumn" => {
            let i = at(columns - 1, columns - 1)?;
            let size = num(p, "size").filter(|v| v.is_finite()).ok_or_else(|| bad(cmd, "`size` is the column's width, a number"))?;
            *widths.get_mut(i).ok_or_else(|| bad(cmd, "`index` isn't a column of the table"))? = size;
        }
        "resizeRow" => {
            let i = at(rows.len().saturating_sub(1), rows.len().saturating_sub(1))?;
            let size = num(p, "size").filter(|v| v.is_finite()).ok_or_else(|| bad(cmd, "`size` is the row's height, a number"))?;
            resize_row(doc, table, i, size)?;
        }
        other => {
            return Err(bad(cmd, format!("`action` is addRow, addColumn, removeRow, removeColumn, resizeColumn or resizeRow, not `{other}`")));
        }
    }
    set_columns(doc, table, &widths);
    restyle(doc, table)?;
    let out = answer(doc, table);
    s.set_selection(vec![table]);
    Ok(out)
}

/// The border between two columns or two rows of the selected table under the pointer: a drag
/// from it sizes the column on its left or the row above it (the table's own edges are its resize
/// handles).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Border {
    table: NodeId,
    pub column: bool,
    index: usize,
    /// The column's width or the row's height at the press, and the press along that axis.
    size: f64,
    at: f64,
}

/// `p` along the table's own axis for a column (x) or a row (y).
fn along(doc: &Document, table: NodeId, column: bool, p: Point) -> f64 {
    let q = across(doc, table, p);
    if column { q.x } else { q.y }
}

/// The index and size among `sizes` laid end to end from 0, but the last, whose end is within
/// `tol` of `v`.
fn border_of(sizes: &[f64], v: f64, tol: f64) -> Option<(usize, f64)> {
    let mut end = 0.0;
    sizes.iter().take(sizes.len().saturating_sub(1)).enumerate().find_map(|(i, s)| {
        end += s;
        ((end - v).abs() <= tol).then_some((i, *s))
    })
}

/// The index among `sizes` laid end to end from 0 that `v` falls in.
fn slot_of(sizes: &[f64], v: f64) -> Option<usize> {
    let mut end = 0.0;
    sizes.iter().position(|s| {
        end += s;
        v >= 0.0 && v < end
    })
}

/// `p` in `table`'s own space, from its top-left corner.
fn across(doc: &Document, table: NodeId, p: Point) -> Point {
    doc.world_transform(table).inverse() * p
}

/// The [`Border`] under `p` at `zoom`, when the selection is one table. On a table that isn't
/// selected, a drag moves it, as in the reference.
pub(crate) fn border_at(doc: &Document, sel: &[NodeId], p: Point, zoom: f64) -> Option<Border> {
    let [table] = *sel else { return None };
    let n = doc.node(table).filter(|n| n.board == Some(BoardItem::Table))?;
    let q = across(doc, table, p);
    let tol = BORDER_PX / zoom.max(1e-6);
    let rows = parts(doc, table).0;
    let column = (-tol..=n.height + tol).contains(&q.y).then(|| border_of(&column_widths(doc, &rows), q.x, tol)).flatten();
    let row = || (-tol..=n.width + tol).contains(&q.x).then(|| border_of(&row_heights(doc, &rows), q.y, tol)).flatten();
    let found = |column: bool, (index, size): (usize, f64)| Border { table, column, index, size, at: if column { q.x } else { q.y } };
    column.map(|c| found(true, c)).or_else(|| row().map(|r| found(false, r)))
}

/// The size `b` drags to with the pointer at `p`.
fn dragged(doc: &Document, b: Border, p: Point) -> f64 {
    b.size + along(doc, b.table, b.column, p) - b.at
}

impl Session {
    /// A press on a column or row border: the table shows as it will be while it is dragged.
    pub(crate) fn table_border_down(&mut self, b: Border, start: Point) -> Result<()> {
        self.begin_interaction(if b.column { "Resize column" } else { "Resize row" })?;
        self.tool.gesture = Gesture::TableBorder(b, start);
        Ok(())
    }

    /// The border dragged.
    pub(crate) fn table_border_drag(&mut self, ev: &PointerEvent, b: Border, start: Point) {
        self.tool.gesture = Gesture::TableBorder(b, start);
        let _ = self.preview(|d, _| {
            let size = dragged(d, b, ev.p());
            if b.column { resize_column(d, b.table, b.index, size) } else { resize_row(d, b.table, b.index, size) }
        });
        if let Ok(ds) = self.ds_mut() {
            ds.revision += 1;
        }
    }

    /// The border let go: `board.tableEdit`, one undo step. A click changes nothing.
    pub(crate) fn table_border_up(&mut self, ev: &PointerEvent, b: Border, start: Point) -> Result<()> {
        self.cancel_interaction()?;
        if within_slop(ev, start) {
            return Ok(());
        }
        let size = dragged(self.doc()?, b, ev.p());
        let action = if b.column { "resizeColumn" } else { "resizeRow" };
        self.execute("board.tableEdit", &json!({"id": b.table, "action": action, "index": b.index, "size": size}))?;
        Ok(())
    }

    /// A press with the Move tool: a click that follows on the selected table picks a cell.
    pub(crate) fn table_press(&mut self, sel: &[NodeId], p: Point) {
        let table = self.doc().ok().and_then(|d| match sel {
            [t] => table_of(d, *t).filter(|found| found == t),
            _ => None,
        });
        self.tool.table_press = table.map(|_| p);
        if table.is_none() {
            self.tool.table_cell = None;
        }
    }

    /// The release of [`Self::table_press`]: the cell under it is the active one.
    pub(crate) fn table_release(&mut self, ev: &PointerEvent) {
        if self.tool.table_press.take().is_none_or(|s| !within_slop(ev, s)) {
            return;
        }
        let cell = (|| {
            let doc = self.doc().ok()?;
            let table = *self.selection().first()?;
            table_of(doc, table).filter(|t| *t == table)?;
            let q = across(doc, table, ev.p());
            let rows = parts(doc, table).0;
            let row = slot_of(&row_heights(doc, &rows), q.y).and_then(|i| rows.get(i).copied())?;
            slot_of(&column_widths(doc, &rows), q.x).and_then(|i| cells(doc, row).get(i).copied())
        })();
        self.tool.table_cell = cell;
    }
}

/// The cells of the tables `touched` layers are in as tall as their rows: a row hugs its tallest
/// cell, and a cell's colour reaches the row's line.
pub(crate) fn settle_cells(doc: &mut Document, touched: &BTreeSet<NodeId>, m: &dyn lantern_fig_layout::Measure) {
    let tables: BTreeSet<NodeId> = touched.iter().filter_map(|id| table_of(doc, *id)).collect();
    for table in tables {
        let rows = parts(doc, table).0;
        // Every cell hugs its text again (a cell stretched last time may now be too tall), then
        // its row and the table hug them.
        for row in &rows {
            for c in cells(doc, *row) {
                if !is_merged_slave(doc, c) {
                    lantern_fig_layout::layout_frame(doc, c, m);
                }
            }
            lantern_fig_layout::layout_frame(doc, *row, m);
        }
        lantern_fig_layout::layout_frame(doc, table, m);
        for row in rows {
            let Some(tall) = row_content(doc, row) else { continue };
            for c in cells(doc, row) {
                if !is_merged_slave(doc, c)
                    && let Some(n) = doc.node_mut(c).filter(|n| n.height < tall)
                {
                    n.height = tall;
                }
            }
        }
    }
}

/// The table cell `id` is or is in.
fn cell_of(doc: &Document, id: NodeId) -> Option<NodeId> {
    let in_table = |c: &NodeId| {
        let row = doc.node(*c).and_then(|n| n.parent);
        row.and_then(|r| doc.node(r)).and_then(|r| r.parent).and_then(|t| doc.node(t)).is_some_and(|t| t.board == Some(BoardItem::Table))
    };
    std::iter::once(id).chain(doc.ancestors(id)).find(in_table)
}

/// The cells `ids` name: every cell of a table, and the cell a layer is or is in.
pub(crate) fn cells_of(doc: &Document, ids: &[NodeId]) -> Vec<NodeId> {
    let of = |id: &NodeId| {
        if doc.node(*id).is_some_and(|n| n.board == Some(BoardItem::Table)) {
            parts(doc, *id).0.iter().flat_map(|r| cells(doc, *r)).collect()
        } else {
            cell_of(doc, *id).into_iter().collect::<Vec<_>>()
        }
    };
    ids.iter().flat_map(of).collect()
}

/// The cell the board colours apply to: the one last clicked in the selected table.
pub fn active_cell(s: &Session) -> Option<NodeId> {
    let (cell, ds) = (s.tool.table_cell?, s.ds().ok()?);
    let [table] = ds.selection.as_slice() else { return None };
    (table_of(&ds.doc, *table) == Some(*table) && ds.doc.is_ancestor(*table, cell)).then_some(cell)
}

/// A double-click on a table: type in the cell under the pointer (`leaf`). False when it hit no
/// cell (a column line, the table's edge).
pub(crate) fn edit_cell(s: &mut Session, doc: &Document, leaf: NodeId) -> Result<bool> {
    let Some(cell) = cell_of(doc, leaf) else { return Ok(false) };
    let Some(text) = cell_text_id(doc, cell) else { return Ok(false) };
    textedit::begin(s, text, None, false)?;
    textedit::key(s, "SelectAll", false, false, false)?;
    Ok(true)
}

/// Whether `id` is inside a table (board or design file).
pub(crate) fn in_table(doc: &Document, id: NodeId) -> bool {
    table_of(doc, id).is_some()
}

/// The visible cells' text layers in row-major order for Tab / Shift+Tab navigation when `from` is
/// inside a table; `None` outside tables.
pub(crate) fn cell_tab_order(doc: &Document, from: NodeId) -> Option<Vec<NodeId>> {
    let table = table_of(doc, from)?;
    let (rows, _) = parts(doc, table);
    let mut order = Vec::new();
    for r in rows {
        for c in cells(doc, r) {
            if is_merged_slave(doc, c) || !doc.node(c).is_some_and(|n| n.visible) {
                continue;
            }
            if let Some(t) = cell_text_id(doc, c) {
                order.push(t);
            }
        }
    }
    Some(order)
}

fn cell_text_id(doc: &Document, cell: NodeId) -> Option<NodeId> {
    cells(doc, cell).into_iter().find(|c| doc.node(*c).is_some_and(|n| matches!(n.kind, NodeKind::Text(_))))
}

/// Parse TSV (via [`spreadsheet_cells`]) or comma-separated CSV rows into a rectangular grid.
pub fn parse_tabular(text: &str) -> Vec<Vec<String>> {
    if let Some((rows, _)) = spreadsheet_cells(text) {
        return rows;
    }
    let text = text.strip_suffix("\r\n").or_else(|| text.strip_suffix(['\n', '\r'])).unwrap_or(text);
    if text.is_empty() {
        return Vec::new();
    }
    let mut rows = Vec::new();
    for line in text.lines().take(MAX_ROWS) {
        let mut row = Vec::new();
        let mut cell = String::new();
        let mut quoted = false;
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            if quoted {
                match c {
                    '"' if chars.peek() == Some(&'"') => {
                        chars.next();
                        cell.push('"');
                    }
                    '"' => quoted = false,
                    c => cell.push(c),
                }
            } else {
                match c {
                    '"' if cell.is_empty() => quoted = true,
                    ',' => row.push(std::mem::take(&mut cell)),
                    c => cell.push(c),
                }
            }
        }
        row.push(cell);
        row.truncate(MAX_COLUMNS);
        rows.push(row);
    }
    rows
}

fn design_table_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "table.create";
    let given: Vec<Vec<String>> = if let Some(tsv) = get(p, "tsv").and_then(Value::as_str) {
        parse_tabular(tsv)
    } else {
        match get(p, "cells") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(rows)) => rows
                .iter()
                .map(|r| match r {
                    Value::Array(c) => c.iter().map(|t| t.as_str().map(str::to_string).ok_or_else(|| bad(cmd, "`cells` holds text"))).collect(),
                    _ => Err(bad(cmd, "`cells` is a list of rows, each a list of texts")),
                })
                .collect::<Result<_>>()?,
            Some(_) => return Err(bad(cmd, "`cells` is a list of rows, each a list of texts")),
        }
    };
    let widest = given.iter().map(Vec::len).max().unwrap_or(0);
    let rows = count(cmd, p, "rows", if given.is_empty() { 3 } else { given.len() }, MAX_ROWS)?;
    let columns = count(cmd, p, "columns", if widest == 0 { 3 } else { widest }, MAX_COLUMNS)?;
    if given.len() > rows || widest > columns {
        return Err(bad(cmd, format!("`cells` doesn't fit in {rows} × {columns}")));
    }
    let texts: Vec<Vec<&str>> =
        (0..rows).map(|r| (0..columns).map(|c| given.get(r).and_then(|row| row.get(c)).map_or("", String::as_str)).collect()).collect();
    let (w, h) = (CELL_W * columns as f64, CELL_H * rows as f64);
    let view = &s.ds()?.view;
    let at = (num_or(p, "x", view.cx - w / 2.0), num_or(p, "y", view.cy - h / 2.0));
    if !(at.0.is_finite() && at.1.is_finite()) {
        return Err(bad(cmd, "`x` and `y` are finite numbers"));
    }
    let alternating = get(p, "alternatingFills").and_then(Value::as_bool).unwrap_or(false);
    let page = s.page()?;
    let doc = s.doc_mut()?;
    let table = make_table(doc, page, at, &texts)?;
    if alternating {
        doc.get_mut(table)?.plugin_data.insert(ALT_KEY.into(), "1".into());
        restyle(doc, table)?;
    }
    let out = answer(doc, table);
    s.set_selection(vec![table]);
    Ok(out)
}

fn target_table(s: &Session, p: &Value, cmd: &str) -> Result<NodeId> {
    let target = id(p, "id").or_else(|| s.selection().first().copied()).ok_or_else(|| EngineError::Disabled(cmd.into(), "select a table".into()))?;
    let doc = s.doc()?;
    doc.get(target)?;
    table_of(doc, target).ok_or_else(|| bad(cmd, "that isn't a table"))
}

fn design_edit_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "table.edit";
    let table = target_table(s, p, cmd)?;
    let action = req_string(cmd, p, "action")?;
    match action.as_str() {
        "toggleAlternating" => {
            let doc = s.doc_mut()?;
            let on = doc.get(table)?.plugin_data.get(ALT_KEY).is_some_and(|v| v == "1");
            if on {
                doc.get_mut(table)?.plugin_data.remove(ALT_KEY);
            } else {
                doc.get_mut(table)?.plugin_data.insert(ALT_KEY.into(), "1".into());
            }
            restyle(doc, table)?;
            let out = answer(doc, table);
            s.set_selection(vec![table]);
            Ok(out)
        }
        "pasteTsv" => {
            let raw = req_string(cmd, p, "tsv")?;
            let grid = parse_tabular(&raw);
            if grid.is_empty() {
                return Err(bad(cmd, "`tsv` has no cells"));
            }
            let start_r = opt_index(cmd, p, "row")?.unwrap_or(0);
            let start_c = opt_index(cmd, p, "col")?.unwrap_or(0);
            let need_rows = (start_r + grid.len()).min(MAX_ROWS);
            let need_cols = (start_c + grid.iter().map(Vec::len).max().unwrap_or(0)).min(MAX_COLUMNS);
            let doc = s.doc_mut()?;
            let (mut rows, _) = parts(doc, table);
            let mut widths = column_widths(doc, &rows);
            while widths.len() < need_cols {
                for r in &rows {
                    make_cell(doc, *r, None, CELL_W, "")?;
                }
                widths.push(CELL_W);
            }
            while rows.len() < need_rows {
                let row = make_row(doc, table, Some(rows.len()), &widths, &vec![""; widths.len()])?;
                rows.push(row);
            }
            for (dr, row_vals) in grid.iter().enumerate() {
                let Some(&row_id) = rows.get(start_r + dr) else { break };
                let row_cells = cells(doc, row_id);
                for (dc, val) in row_vals.iter().enumerate() {
                    let Some(&cell_id) = row_cells.get(start_c + dc) else { break };
                    if let Some(tid) = cell_text_id(doc, cell_id)
                        && let Some(NodeKind::Text(t)) = doc.node_mut(tid).map(|n| &mut n.kind)
                    {
                        t.characters = val.clone();
                    }
                }
            }
            set_columns(doc, table, &widths);
            restyle(doc, table)?;
            let out = answer(doc, table);
            s.set_selection(vec![table]);
            Ok(out)
        }
        _ => apply_structural_edit(s, p, cmd, table, &action),
    }
}

fn apply_structural_edit(s: &mut Session, p: &Value, cmd: &str, table: NodeId, action: &str) -> Result<Value> {
    let index = opt_index(cmd, p, "index")?;
    let (rows, _) = parts(s.doc()?, table);
    let columns = {
        let d = s.doc()?;
        rows.first().map_or(0, |r| cells(d, *r).len()).max(1)
    };
    let mut widths = column_widths(s.doc()?, &rows);
    let doc = s.doc_mut()?;
    let at = |end: usize, last: usize| match index {
        Some(i) if i > end => Err(bad(cmd, format!("`index` is from 0 to {end}"))),
        Some(i) => Ok(i),
        None => Ok(last),
    };
    match action {
        "addRow" => {
            if rows.len() >= MAX_ROWS {
                return Err(bad(cmd, format!("a table has at most {MAX_ROWS} rows")));
            }
            let i = at(rows.len(), rows.len())?;
            let child = rows.get(i).or(rows.last()).and_then(|r| doc.node(table).and_then(|t| t.children.iter().position(|c| c == r)));
            let child = child.map(|c| if i >= rows.len() { c + 1 } else { c });
            make_row(doc, table, child, &widths, &vec![""; widths.len()])?;
        }
        "removeRow" => {
            if rows.len() <= 1 {
                return Err(bad(cmd, "a table keeps at least one row"));
            }
            let i = at(rows.len() - 1, rows.len() - 1)?;
            if let Some(r) = rows.get(i) {
                doc.remove(*r)?;
            }
        }
        "addColumn" => {
            if columns >= MAX_COLUMNS {
                return Err(bad(cmd, format!("a table has at most {MAX_COLUMNS} columns")));
            }
            let i = at(columns, columns)?;
            for r in &rows {
                make_cell(doc, *r, Some(i), CELL_W, "")?;
            }
            widths.insert(i.min(widths.len()), CELL_W);
        }
        "removeColumn" => {
            if columns <= 1 {
                return Err(bad(cmd, "a table keeps at least one column"));
            }
            let i = at(columns - 1, columns - 1)?;
            for r in &rows {
                if let Some(c) = cells(doc, *r).get(i) {
                    doc.remove(*c)?;
                }
            }
            if i < widths.len() {
                widths.remove(i);
            }
        }
        "resizeColumn" => {
            let i = at(columns - 1, columns - 1)?;
            let size = num(p, "size").filter(|v| v.is_finite()).ok_or_else(|| bad(cmd, "`size` is the column's width, a number"))?;
            *widths.get_mut(i).ok_or_else(|| bad(cmd, "`index` isn't a column of the table"))? = size;
        }
        "resizeRow" => {
            let i = at(rows.len().saturating_sub(1), rows.len().saturating_sub(1))?;
            let size = num(p, "size").filter(|v| v.is_finite()).ok_or_else(|| bad(cmd, "`size` is the row's height, a number"))?;
            resize_row(doc, table, i, size)?;
        }
        other => {
            return Err(bad(
                cmd,
                format!("`action` is addRow, addColumn, removeRow, removeColumn, resizeColumn, resizeRow, toggleAlternating or pasteTsv, not `{other}`"),
            ));
        }
    }
    set_columns(doc, table, &widths);
    restyle(doc, table)?;
    let out = answer(doc, table);
    s.set_selection(vec![table]);
    Ok(out)
}

fn req_index(cmd: &str, p: &Value, key: &str) -> Result<usize> {
    opt_index(cmd, p, key)?.ok_or_else(|| bad(cmd, format!("`{key}` is a non-negative integer")))
}

fn merge_cells_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "table.mergeCells";
    let table = target_table(s, p, cmd)?;
    let start_row = req_index(cmd, p, "startRow")?;
    let start_col = req_index(cmd, p, "startCol")?;
    let end_row = req_index(cmd, p, "endRow")?;
    let end_col = req_index(cmd, p, "endCol")?;
    let doc = s.doc()?;
    let (rows, _) = parts(doc, table);
    let cols = rows.first().map_or(0, |r| cells(doc, *r).len());
    if start_row > end_row || start_col > end_col || end_row >= rows.len() || end_col >= cols {
        return Err(bad(cmd, "merge range is outside the table"));
    }
    if start_row == end_row && start_col == end_col {
        return Err(bad(cmd, "select at least two cells to merge"));
    }
    let widths = column_widths(doc, &rows);
    let mut range_cells = Vec::new();
    for r in start_row..=end_row {
        let row_cells = cells(doc, rows[r]);
        for c in start_col..=end_col {
            let cid = *row_cells.get(c).ok_or_else(|| bad(cmd, "merge range is outside the table"))?;
            let n = doc.get(cid)?;
            if n.plugin_data.contains_key(MERGED_INTO_KEY) || n.child_layout.grid_column_span > 1 || n.child_layout.grid_row_span > 1 {
                return Err(bad(cmd, "cannot merge cells that are already merged"));
            }
            range_cells.push(cid);
        }
    }
    let anchor = *range_cells.first().ok_or_else(|| bad(cmd, "empty merge range"))?;
    let col_span = (end_col - start_col + 1) as u32;
    let row_span = (end_row - start_row + 1) as u32;
    let doc = s.doc_mut()?;
    let mut joined = cell_text_id(doc, anchor)
        .and_then(|tid| doc.node(tid))
        .and_then(|n| match &n.kind {
            NodeKind::Text(t) => Some(t.characters.clone()),
            _ => None,
        })
        .unwrap_or_default();
    let anchor_key = anchor.0.to_string();
    for &cid in range_cells.iter().skip(1) {
        if let Some(tid) = cell_text_id(doc, cid)
            && let Some(NodeKind::Text(t)) = doc.node_mut(tid).map(|n| &mut n.kind)
            && !t.characters.is_empty()
        {
            if !joined.is_empty() {
                joined.push(' ');
            }
            joined.push_str(&t.characters);
            t.characters.clear();
        }
        let n = doc.get_mut(cid)?;
        n.visible = false;
        n.plugin_data.insert(MERGED_INTO_KEY.into(), anchor_key.clone());
    }
    if let Some(tid) = cell_text_id(doc, anchor)
        && let Some(NodeKind::Text(t)) = doc.node_mut(tid).map(|n| &mut n.kind)
    {
        t.characters = joined;
    }
    let a = doc.get_mut(anchor)?;
    a.child_layout.grid_column_span = col_span;
    a.child_layout.grid_row_span = row_span;
    set_columns(doc, table, &widths);
    restyle(doc, table)?;
    Ok(json!({"id": table, "mergedCell": anchor, "colSpan": col_span, "rowSpan": row_span}))
}

fn split_cell_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "table.splitCell";
    let table = target_table(s, p, cmd)?;
    let row = req_index(cmd, p, "row")?;
    let col = req_index(cmd, p, "col")?;
    let doc = s.doc()?;
    let (rows, _) = parts(doc, table);
    let widths = column_widths(doc, &rows);
    let row_id = *rows.get(row).ok_or_else(|| bad(cmd, "`row` is outside the table"))?;
    let picked = *cells(doc, row_id).get(col).ok_or_else(|| bad(cmd, "`col` is outside the table"))?;
    let anchor = doc
        .get(picked)?
        .plugin_data
        .get(MERGED_INTO_KEY)
        .and_then(|v| v.parse::<u64>().ok())
        .map(NodeId)
        .unwrap_or(picked);
    let anchor_key = anchor.0.to_string();
    let doc = s.doc_mut()?;
    if let Some(a) = doc.node_mut(anchor) {
        a.child_layout.grid_column_span = 0;
        a.child_layout.grid_row_span = 0;
    }
    for &r in &rows {
        for c in cells(doc, r) {
            if let Some(n) = doc.node_mut(c)
                && n.plugin_data.get(MERGED_INTO_KEY).is_some_and(|v| v == &anchor_key)
            {
                n.plugin_data.remove(MERGED_INTO_KEY);
                n.visible = true;
            }
        }
    }
    set_columns(doc, table, &widths);
    restyle(doc, table)?;
    Ok(answer(doc, table))
}

#[cfg(test)]
mod design_table_tests {
    use super::*;

    #[test]
    fn design_table_create_merge_split_and_tab_order() {
        let mut s = Session::new();
        s.execute("file.new", &json!({})).unwrap();
        let created = s
            .execute("table.create", &json!({"tsv": "A\tB\tC\n1\t2\t3\n4\t5\t6", "alternatingFills": true}))
            .unwrap();
        let table = NodeId(created["id"].as_u64().unwrap());
        assert_eq!(created["rows"], 3);
        assert_eq!(created["columns"], 3);
        let doc = s.doc().unwrap();
        let (rows, _) = parts(doc, table);
        assert!(!doc.get(rows[1]).unwrap().fills.is_empty(), "alternating fill applied on row 1");
        assert!(doc.get(rows[2]).unwrap().fills.is_empty(), "row 2 stays unshaded");

        // Merge (0,0)..=(0,1): combines "A" + "B", hides (0,1), widens (0,0).
        let merged = s
            .execute("table.mergeCells", &json!({"id": table, "startRow": 0, "startCol": 0, "endRow": 0, "endCol": 1}))
            .unwrap();
        assert_eq!(merged["colSpan"], 2);
        assert_eq!(merged["rowSpan"], 1);
        let doc = s.doc().unwrap();
        let r0 = cells(doc, rows[0]);
        assert_eq!(doc.get(r0[0]).unwrap().child_layout.grid_column_span, 2);
        assert!(!doc.get(r0[1]).unwrap().visible);
        assert!((doc.get(r0[0]).unwrap().width - 2.0 * CELL_W).abs() < 1e-6);
        let t0 = cell_text_id(doc, r0[0]).unwrap();
        let NodeKind::Text(td) = &doc.get(t0).unwrap().kind else { panic!("expected text") };
        assert_eq!(td.characters, "A B");

        // Tab order skips the merged hidden cell (8 visible cells instead of 9).
        let order = cell_tab_order(doc, t0).unwrap();
        assert_eq!(order.len(), 8);
        assert_eq!(order[0], t0);

        // Overlapping merge is rejected.
        assert!(
            s.execute("table.mergeCells", &json!({"id": table, "startRow": 0, "startCol": 1, "endRow": 1, "endCol": 1})).is_err()
        );

        // Split restores all 9 visible cells and resets column span.
        s.execute("table.splitCell", &json!({"id": table, "row": 0, "col": 0})).unwrap();
        let doc = s.doc().unwrap();
        assert_eq!(doc.get(r0[0]).unwrap().child_layout.grid_column_span, 0);
        assert!(doc.get(r0[1]).unwrap().visible);
        assert_eq!(cell_tab_order(doc, t0).unwrap().len(), 9);
    }

    #[test]
    fn paste_tsv_populates_and_grows_design_table() {
        let mut s = Session::new();
        s.execute("file.new", &json!({})).unwrap();
        let created = s.execute("table.create", &json!({"rows": 2, "columns": 2})).unwrap();
        let table = NodeId(created["id"].as_u64().unwrap());
        let edited = s
            .execute("table.edit", &json!({"id": table, "action": "pasteTsv", "tsv": "Name,Role,Team\nAda,Eng,Core\nGrace,Lead,Core"}))
            .unwrap();
        assert_eq!(edited["rows"], 3);
        assert_eq!(edited["columns"], 3);
        let doc = s.doc().unwrap();
        let (rows, _) = parts(doc, table);
        let c11 = cells(doc, rows[1])[1];
        let t11 = cell_text_id(doc, c11).unwrap();
        let NodeKind::Text(td) = &doc.get(t11).unwrap().kind else { panic!("expected text") };
        assert_eq!(td.characters, "Eng");
    }
}
