//! End-to-end tests: build real .xlsx files, diff them, check what a reviewer would see.

use rust_xlsxwriter::{Color, Format, Workbook, Worksheet};
use xdiffy::diff::{Kind, Options, SheetStatus, WorkbookDiff, diff};
use xdiffy::render::{self, RenderOptions};

fn book(build: impl FnOnce(&mut Workbook)) -> Vec<u8> {
    let mut wb = Workbook::new();
    build(&mut wb);
    wb.save_to_buffer().unwrap()
}

fn sheet<'a>(wb: &'a mut Workbook, name: &str) -> &'a mut Worksheet {
    let ws = wb.add_worksheet();
    ws.set_name(name).unwrap();
    ws
}

/// A small invoice template; `tweak` customises the variant under test.
fn invoice(tweak: impl FnOnce(&mut Worksheet)) -> Vec<u8> {
    book(|wb| {
        let ws = sheet(wb, "Invoice");
        let bold = Format::new().set_bold();
        ws.write_with_format(0, 0, "Invoice {{ invoice.number }}", &bold).unwrap();
        ws.write(1, 0, "Customer").unwrap();
        ws.write(1, 1, "{{ customer.name }}").unwrap();
        for (c, h) in ["Item", "Qty", "Price", "Total"].iter().enumerate() {
            ws.write_with_format(3, c as u16, *h, &bold).unwrap();
        }
        for r in 4..8u32 {
            ws.write(r, 0, format!("Item {}", r - 3)).unwrap();
            ws.write(r, 1, (r - 3) as f64).unwrap();
            ws.write(r, 2, 9.5).unwrap();
            ws.write_formula(r, 3, format!("=B{0}*C{0}", r + 1).as_str()).unwrap();
        }
        ws.write(8, 2, "Total").unwrap();
        ws.write_formula(8, 3, "=SUM(D5:D8)").unwrap();
        tweak(ws);
    })
}

fn run(a: &[u8], b: &[u8]) -> WorkbookDiff {
    run_with(a, b, &Options::default())
}

fn run_with(a: &[u8], b: &[u8], opt: &Options) -> WorkbookDiff {
    let (wa, wb) = (xdiffy::xlsx::read(a).unwrap(), xdiffy::xlsx::read(b).unwrap());
    diff(&wa, &wb, "old.xlsx", "new.xlsx", opt)
}

#[test]
fn identical_workbooks() {
    let a = invoice(|_| {});
    let d = run(&a, &invoice(|_| {}));
    assert!(d.identical, "{d:#?}");
    assert!(render::text::render(&d, &RenderOptions::default()).contains("no differences"));
}

#[test]
fn placeholder_rename_is_one_cell_and_a_placeholder_change() {
    let a = invoice(|_| {});
    let b = invoice(|ws| {
        ws.write(1, 1, "{{ customer.full_name }}").unwrap();
    });
    let d = run(&a, &b);
    assert_eq!(d.sheets.len(), 1);
    let s = &d.sheets[0];
    assert_eq!(s.cells.len(), 1);
    assert_eq!(s.cells[0].addr, "B2");
    assert_eq!(s.cells[0].kind, Kind::Modified);
    assert_eq!(s.cells[0].old.as_deref(), Some("\"{{ customer.name }}\""));
    assert_eq!(d.placeholders.added[0].tag, "{{ customer.full_name }}");
    assert_eq!(d.placeholders.added[0].cells, ["Invoice!B2"]);
    assert_eq!(d.placeholders.removed[0].tag, "{{ customer.name }}");
    assert!(s.styles.is_empty() && s.layout.is_empty());
}

#[test]
fn broken_braces_warn() {
    let a = invoice(|_| {});
    let b = invoice(|ws| {
        ws.write(1, 1, "{{ customer.name }").unwrap();
    });
    let d = run(&a, &b);
    assert_eq!(d.warnings.len(), 1, "{:?}", d.warnings);
    assert!(d.warnings[0].starts_with("Invoice!B2"));
}

/// Same as `invoice` but with an extra item row inserted before the totals.
fn invoice_with_inserted_row() -> Vec<u8> {
    invoice_with_inserted_row_and_sum("=SUM(D5:D9)")
}

fn invoice_with_inserted_row_and_sum(sum: &str) -> Vec<u8> {
    book(|wb| {
        let ws = sheet(wb, "Invoice");
        let bold = Format::new().set_bold();
        ws.write_with_format(0, 0, "Invoice {{ invoice.number }}", &bold).unwrap();
        ws.write(1, 0, "Customer").unwrap();
        ws.write(1, 1, "{{ customer.name }}").unwrap();
        for (c, h) in ["Item", "Qty", "Price", "Total"].iter().enumerate() {
            ws.write_with_format(3, c as u16, *h, &bold).unwrap();
        }
        let rows = [(4, "Item 1", 1.0), (5, "Item 2", 2.0), (6, "Shipping", 1.0), (7, "Item 3", 3.0), (8, "Item 4", 4.0)];
        for (r, name, qty) in rows {
            ws.write(r, 0, name).unwrap();
            ws.write(r, 1, qty).unwrap();
            ws.write(r, 2, 9.5).unwrap();
            ws.write_formula(r, 3, format!("=B{0}*C{0}", r + 1).as_str()).unwrap();
        }
        ws.write(9, 2, "Total").unwrap();
        ws.write_formula(9, 3, sum).unwrap();
    })
}

#[test]
fn inserted_row_does_not_cascade() {
    let d = run(&invoice(|_| {}), &invoice_with_inserted_row());
    let s = &d.sheets[0];
    assert_eq!(s.rows_inserted, ["7"], "{s:#?}");
    assert!(s.rows_deleted.is_empty());
    assert_eq!(s.lines.len(), 1);
    assert_eq!(s.lines[0].cells[0].value, "\"Shipping\"");
    // Formulas that were adjusted for the insertion (=B7*C7 -> =B8*C8, and
    // =SUM(D5:D8) -> =SUM(D5:D9)) are not changes.
    assert!(s.cells.is_empty(), "{:#?}", s.cells);
    assert_eq!(d.summary.rows_inserted, 1);

    // ...but a formula that was NOT adjusted is: the total now misses a row.
    let d = run(&invoice(|_| {}), &invoice_with_inserted_row_and_sum("=SUM(D5:D8)"));
    let s = &d.sheets[0];
    assert_eq!(s.cells.len(), 1, "{:#?}", s.cells);
    assert_eq!(s.cells[0].addr, "D10");
    assert_eq!(s.cells[0].old_addr.as_deref(), Some("D9"));
    assert!(s.cells[0].note.is_some());

    // Reverse direction: a deleted row.
    let d = run(&invoice_with_inserted_row(), &invoice(|_| {}));
    assert_eq!(d.sheets[0].rows_deleted, ["7"]);
    assert!(d.sheets[0].cells.is_empty());

    // Without alignment everything below the insertion differs.
    let d = run_with(&invoice(|_| {}), &invoice_with_inserted_row(), &Options { align: false, ..Default::default() });
    assert!(d.sheets[0].cells.len() > 5);
}

#[test]
fn inserted_column() {
    let grid = |extra: bool| {
        book(|wb| {
            let ws = sheet(wb, "Data");
            for r in 0..6u32 {
                let mut c = 0u16;
                for base in ["name", "qty", "price"] {
                    if extra && base == "qty" {
                        ws.write(r, c, format!("sku-{r}")).unwrap();
                        c += 1;
                    }
                    ws.write(r, c, format!("{base}-{r}")).unwrap();
                    c += 1;
                }
            }
        })
    };
    let d = run(&grid(false), &grid(true));
    let s = &d.sheets[0];
    assert_eq!(s.cols_inserted, ["B"], "{s:#?}");
    assert!(s.cells.is_empty(), "{:#?}", s.cells);
    assert_eq!(s.lines.len(), 1);
    assert_eq!(s.lines[0].axis, "column");
    assert_eq!(s.lines[0].cells.len(), 6);
}

#[test]
fn formatting_changes_are_grouped_into_ranges() {
    let a = invoice(|_| {});
    let b = invoice(|ws| {
        let hdr = Format::new().set_bold().set_background_color(Color::RGB(0xFFFF00));
        for (c, h) in ["Item", "Qty", "Price", "Total"].iter().enumerate() {
            ws.write_with_format(3, c as u16, *h, &hdr).unwrap();
        }
    });
    let d = run(&a, &b);
    let s = &d.sheets[0];
    assert!(s.cells.is_empty());
    assert_eq!(s.styles.len(), 1, "{:#?}", s.styles);
    assert_eq!(s.styles[0].ranges, ["A4:D4"]);
    assert_eq!(s.styles[0].changes.len(), 1);
    assert_eq!(s.styles[0].changes[0].prop, "fill");
    assert_eq!(s.styles[0].changes[0].new, "#FFFF00");

    let quiet = run_with(&a, &b, &Options { styles: false, ..Default::default() });
    assert!(quiet.identical);
}

#[test]
fn layout_changes() {
    let a = invoice(|_| {});
    let b = invoice(|ws| {
        ws.set_column_width(0, 30).unwrap();
        ws.merge_range(10, 0, 10, 3, "Thank you", &Format::new()).unwrap();
        ws.set_freeze_panes(4, 0).unwrap();
    });
    let d = run(&a, &b);
    let s = &d.sheets[0];
    let has = |what: &str| s.layout.iter().any(|c| c.what == what);
    assert!(has("column width") && has("merge") && has("freeze panes"), "{:#?}", s.layout);
    let merge = s.layout.iter().find(|c| c.what == "merge").unwrap();
    assert_eq!((merge.kind, merge.key.as_str()), (Kind::Added, "A11:D11"));
}

#[test]
fn merges_follow_inserted_rows() {
    let make = |shift: u32| {
        book(|wb| {
            let ws = sheet(wb, "S");
            let mut r = 0;
            for i in 0..6u32 {
                if shift == 1 && i == 2 {
                    ws.write(r, 0, "NEW ROW").unwrap();
                    r += 1;
                }
                if i == 4 {
                    ws.merge_range(r, 0, r, 2, "merged title", &Format::new()).unwrap();
                } else {
                    ws.write(r, 0, format!("row {i}")).unwrap();
                }
                r += 1;
            }
        })
    };
    let d = run(&make(0), &make(1));
    let s = &d.sheets[0];
    assert_eq!(s.rows_inserted, ["3"]);
    assert!(s.layout.is_empty(), "merge should move with its row: {:#?}", s.layout);
    assert!(s.cells.is_empty());
}

#[test]
fn sheets_added_removed_renamed() {
    let a = book(|wb| {
        let ws = sheet(wb, "Main");
        for r in 0..10u32 {
            ws.write(r, 0, format!("line {r}")).unwrap();
        }
        sheet(wb, "Old").write(0, 0, "bye").unwrap();
    });
    let b = book(|wb| {
        let ws = sheet(wb, "Summary");
        for r in 0..10u32 {
            ws.write(r, 0, format!("line {r}")).unwrap();
        }
        ws.write(2, 1, "note").unwrap();
        sheet(wb, "Fresh").write(0, 0, "{{ hi }}").unwrap();
    });
    let d = run(&a, &b);
    let by = |n: &str| d.sheets.iter().find(|s| s.name == n).unwrap();
    assert_eq!(by("Summary").status, SheetStatus::Renamed);
    assert_eq!(by("Summary").old_name.as_deref(), Some("Main"));
    assert_eq!(by("Summary").cells.len(), 1);
    assert_eq!(by("Fresh").status, SheetStatus::Added);
    assert_eq!(by("Old").status, SheetStatus::Removed);
    assert_eq!(d.summary.sheets_added, 1);
}

#[test]
fn values_types_and_dates() {
    let make = |n: f64, flag: bool, serial: f64| {
        book(|wb| {
            let ws = sheet(wb, "S");
            ws.write(0, 0, n).unwrap();
            ws.write(1, 0, flag).unwrap();
            ws.write_with_format(2, 0, serial, &Format::new().set_num_format("yyyy-mm-dd")).unwrap();
            ws.write(3, 0, "42").unwrap();
        })
    };
    let d = run(&make(1.5, true, 45306.0), &make(2.5, false, 45307.0));
    let cells = &d.sheets[0].cells;
    assert_eq!(cells.len(), 3);
    assert_eq!((cells[0].old.as_deref(), cells[0].new.as_deref()), (Some("1.5"), Some("2.5")));
    assert_eq!((cells[1].old.as_deref(), cells[1].new.as_deref()), (Some("TRUE"), Some("FALSE")));
    assert_eq!((cells[2].old.as_deref(), cells[2].new.as_deref()), (Some("2024-01-15"), Some("2024-01-16")));
}

#[test]
fn frontends_render() {
    let a = invoice(|_| {});
    let b = invoice(|ws| {
        ws.write(1, 1, "{{ customer.full_name }} | VIP").unwrap();
        ws.set_column_width(0, 30).unwrap();
    });
    let d = run(&a, &b);
    let text = render::text::render(&d, &RenderOptions::default());
    assert!(text.contains("@@ sheet: Invoice @@"), "{text}");
    assert!(text.contains("~ B2: \"{{ customer.name }}\" → \"{{ customer.full_name }} | VIP\""), "{text}");
    assert!(!text.contains('\x1b'));
    let colored = render::text::render(&d, &RenderOptions { color: true, ..Default::default() });
    assert!(colored.contains('\x1b'));

    let md = render::markdown::render(&d, &RenderOptions::default());
    assert!(md.contains("<details open>") && md.contains("\\| VIP"), "{md}");

    let json: serde_json::Value = serde_json::from_str(&render::json(&d)).unwrap();
    assert_eq!(json["sheets"][0]["cells"][0]["addr"], "B2");
    assert_eq!(json["summary"]["cells_modified"], 1);
    assert_eq!(json["identical"], false);
}

#[test]
fn empty_input_is_an_empty_workbook() {
    let b = invoice(|_| {});
    let d = run(&[], &b);
    assert_eq!(d.sheets[0].status, SheetStatus::Added);
    assert!(d.summary.cells_added > 10);
    assert!(xdiffy::xlsx::read(b"not a zip").is_err());
}

#[test]
fn large_sheet_is_fast() {
    let make = |tweak: bool| {
        book(|wb| {
            let ws = sheet(wb, "Big");
            for r in 0..20_000u32 {
                for c in 0..10u16 {
                    if tweak && r == 12_345 && c == 4 {
                        ws.write(r, c, "CHANGED").unwrap();
                    } else {
                        ws.write(r, c, (r * 10 + c as u32) as f64).unwrap();
                    }
                }
            }
        })
    };
    let (a, b) = (make(false), make(true));
    let t = std::time::Instant::now();
    let d = run(&a, &b);
    assert_eq!(d.sheets[0].cells.len(), 1);
    assert_eq!(d.sheets[0].cells[0].addr, "E12346");
    // Generous bound: debug builds on slow CI. Release takes a few dozen ms.
    assert!(t.elapsed().as_secs() < 20, "took {:?}", t.elapsed());
}
