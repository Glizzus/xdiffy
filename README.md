# xdiffy

A semantic, text-first diff for `.xlsx` workbooks — built for reviewing Excel
**templates** (`{{ value }}`-style) and their formatting.

It sits between two bad options: XML surgery on the zipped parts, and opening
two Excel windows side by side. xdiffy compares what a person *sees* — cell
content, formulas, formatting, layout — and ignores the metadata churn that
makes raw `.xlsx` diffs useless.

```console
$ xdiffy old.xlsx new.xlsx
--- old.xlsx
+++ new.xlsx
sheets: 2 modified, 1 added · cells: 7 changed, 3 added · rows: +1 · formatting: 4 cells · layout: 4 changes · placeholders: +2 -1
! Invoice!B4: opening {{ without closing }}: "{{ invoice.po_number }"

@@ placeholders @@
- {{ customer.name }}  (Invoice!B2)
+ {{ customer.display_name }}  (Invoice!B2, Invoice!A15)
+ {{ tax_rate }}  (Invoice!D12)

@@ sheet: Invoice @@
  rows inserted: 4
+ row 4: A4 "PO number" | B4 "{{ invoice.po_number }"
~ B2: "{{ customer.name }}" → "{{ customer.display_name }}"
~ D8 (was D7): =B7*C7  (text unchanged, but its references were not adjusted for the shifted rows/columns)
~ D12 (was D11): =D10*0.2 → =D11*{{ tax_rate }}
~ A15 (was A14):
    - "Thank you for your business!"
    + "Thank you for your business, {{ customer.display_name }}!"
~ format A6:D6: fill #DDEBF7 → #FFF2CC
+ freeze panes: A7
~ column width A: 32 → 40
~ validation B4: list "Net 15,Net 30"  (did not move with the shifted rows/columns; the cells it covered are now at B5)

@@ sheet: Lookup @@
~ B3: 30 → 35

@@ sheet: Notes (sheet added) @@
+ row 1: A1 "internal"
```

## What it understands

| Area | Details |
|---|---|
| **Content** | Text, numbers, booleans, errors, dates (shown as ISO dates), formulas (shared formulas expanded). Text is quoted, so `"42"` and `42` are distinguishable. |
| **Templates** | `{{ value }}` and `{% tag %}` inventory: which placeholders appeared or disappeared, and where. New brace mistakes (`{{ name }`, stray `}}`, empty `{{ }}`) are flagged as warnings. |
| **Inserted / deleted rows & columns** | Rows and columns are aligned before comparing, so inserting a row is *one* insertion, not a cascade. Formulas (including ones on *other* sheets), merges, validations, conditional formats and named ranges that correctly shifted are not reported; ones that **failed** to shift (a classic bug when editing with scripts) are called out. |
| **Formatting** | Font, size, bold/italic/underline/strike, colours (theme colours and tints resolved to `#RRGGBB`), fill, borders, number format, alignment, wrap, protection. Identical changes are grouped into ranges (`A4:D4`). |
| **Layout** | Column widths, row heights, hidden rows/columns, merges, freeze panes, conditional formats, data validations, hyperlinks, comments, tables, autofilter, tab colour, sheet visibility/protection, page orientation/paper/scale. |
| **Workbook** | Sheets added / removed / renamed (detected by content) / reordered, defined names, date system (1900/1904), images and charts (by content hash). |
| **Ignored on purpose** | Document metadata, calc chain, style-table reshuffling, shared-string order, cached formula results (opt in with `--cached-values`), view state. A load-and-save round trip through another tool diffs as "no differences". |

## Install

```sh
cargo install --path .        # from a checkout; produces a single static-ish ~1 MB binary
```

No runtime dependencies. Builds on Linux, macOS and Windows.

## Usage

```text
xdiffy [diff] [OPTIONS] <OLD> <NEW>     Compare two workbooks
xdiffy show [OPTIONS] <FILE>            Dump one workbook as stable text
xdiffy placeholders [OPTIONS] <FILE>    List {{ template }} tags and brace problems
```

`<OLD>`/`<NEW>` can be a path, a git object such as `HEAD~1:templates/invoice.xlsx`,
or `/dev/null` (an empty workbook, for added/deleted files).

| Option | Meaning |
|---|---|
| `-f, --format text\|markdown\|json` | Output frontend (default `text`) |
| `-s, --sheet NAME` | Restrict to a sheet (repeatable) |
| `--no-style`, `--no-layout`, `--content-only` | Narrow what is compared |
| `--cached-values` | Also compare cached formula results |
| `--no-align` | Plain cell-by-cell comparison, no row/column alignment |
| `--stat` | Summary only |
| `--max-changes N` | Cap lines per sheet (default: unlimited; 150 for markdown) |
| `--max-cell-chars N` | Clip long values around the point of difference (default 200, `0` = never) |
| `--label NAME` | Name to show instead of the two paths |
| `--color auto\|always\|never` | Honours `NO_COLOR` |
| `--exit-code` / `-q` | Exit `1` when the workbooks differ (`-q`: and print nothing) |

Exit status: `0` success, `1` differences found (only with `--exit-code`/`-q`), `2` error.

### For human reviewers: git

```sh
xdiffy HEAD:template.xlsx template.xlsx        # what did I change?
xdiffy main:template.xlsx my-branch:template.xlsx

# Make `git diff`, `git log -p` and `git show` readable for workbooks:
echo '*.xlsx diff=xlsx' >> .gitattributes
git config diff.xlsx.textconv 'xdiffy show'

# Or use the semantic diff itself as git's external diff:
GIT_EXTERNAL_DIFF=xdiffy git diff --ext-diff
```

### For automation: GitHub pull requests

`--format markdown` renders a PR comment (collapsible section per sheet, sized
to fit GitHub's comment limit). A ready-to-copy workflow lives in
[`examples/github-workflow.yml`](examples/github-workflow.yml).

### For AI agents: a fast edit–check loop

- `xdiffy show file.xlsx` — the workbook as plain text, one cell per line, with
  formatting in braces. Far cheaper than a screenshot, far more faithful than
  raw XML.
- `xdiffy before.xlsx after.xlsx` — verify an edit did what was intended *and
  nothing else* (stale formulas and unmoved merges after a row insert show up
  immediately).
- `xdiffy -f json …` — the same diff as structured data.
- `xdiffy placeholders file.xlsx --exit-code` — lint template tags.

## Reading the text output

```text
+ added    - removed    ~ modified    ! template warning
~ B6 (was B5): …       cell content changed; the cell also moved from B5 to B6
+ row 14: A14 "x" | …  a whole inserted row (or `column C`), with its content
~ format A1:D1: …      formatting change applied to a range
```

Values are literals: `"text"`, `42`, `TRUE`, `#N/A`, `2024-01-31`, `=SUM(A1:A9)`.

## Architecture

```text
.xlsx bytes ──▶ xlsx::read ──▶ model::Workbook ──▶ diff::diff ──▶ diff::WorkbookDiff ──▶ render::{text, markdown, json}
                 (zip + XML)    (format-neutral)    (align + compare)   (frontend-neutral)      (frontends)
```

| Module | Role |
|---|---|
| `src/xlsx/` | Streaming OOXML reader (workbook, shared strings, styles + theme, sheets parsed in parallel) |
| `src/model.rs` | What a person sees: cells, resolved styles, layout |
| `src/align.rs` | Myers diff + similarity pairing for row/column alignment |
| `src/formula.rs` | Reference scanner: shared-formula expansion, shift-aware formula comparison |
| `src/template.rs` | `{{ }}` / `{% %}` scanner and lint |
| `src/diff.rs` | The diff engine and its serialisable result types |
| `src/render/` | Frontends. Each consumes the same `WorkbookDiff`; adding one (HTML, SARIF, …) touches nothing else |

The library crate (`xdiffy`) exposes all of this, so other tools can embed the
engine and bring their own frontend.

## Limitations

- `.xlsx` / `.xlsm` / `.xltx` only (no legacy `.xls`, no `.xlsb`).
- Charts, images and drawings are compared by content hash: you learn *that*
  one changed, not how.
- Pivot tables, macros and sparklines are not inspected.
- Print headers/footers, margins and outline grouping are not read.
- Array formulas are treated as ordinary formulas.
- When a sheet is renamed, formulas elsewhere that follow the rename are
  reported as changed.
- A zero-byte file is read as an empty workbook (that is how added/deleted
  files arrive from git).

## Development

```sh
cargo test            # unit tests, end-to-end tests, CLI tests and the workbook corpus
cargo clippy --all-targets
cargo fmt
```

The bulk of the testing is a corpus of 163 workbook pairs in
[`tests/corpus`](tests/corpus/README.md): each has a stated intent, a golden
diff, and is checked against a set of invariants. Add a case there whenever
you find a workbook xdiffy gets wrong.
