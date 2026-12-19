# xdiffy

A semantic, text-first diff for `.xlsx` workbooks — built for reviewing Excel
**templates**: their values, styles and formatting.

It sits between two bad options: XML surgery on the zipped parts, and opening
two Excel windows side by side. xdiffy compares what a person *sees* — cell
content, formulas, formatting, layout — and ignores the metadata churn that
makes raw `.xlsx` diffs useless.

```console
$ xdiffy old.xlsx new.xlsx
--- old.xlsx
+++ new.xlsx
sheets: 2 modified, 1 added · cells: 2 changed, 6 added · rows: +1 · formatting: 5 cells · layout: 1 change

@@ sheet: Sheet @@
  rows inserted: 7
+ row 7: A7 "Sprocket" | B7 4 | C7 1.5 | D7 =B7*C7
~ B2: "{{ customer }}" → "{{ client }}"
+ A13: "Thank you, {{ client }}!"
~ format A1: size 16 → 18
~ format A4:D4: fill #DDEBF7 → #FFF2CC
~ column width A: 32 → 40

@@ sheet: Lookup @@
~ B3: 30 → 35

@@ sheet: Changelog (sheet added) @@
+ row 1: A1 "v2: sprocket line, new header colour"
```

## What it understands

| Area | Details |
|---|---|
| **Content** | Text, numbers, booleans, errors, dates (shown as ISO dates), formulas (shared formulas expanded). Text is quoted, so `"42"` and `42` are distinguishable. |
| **Template markers** | `{{ value }}` is ordinary cell text: a changed marker shows up as the cell change it is. xdiffy keeps no inventory of markers and does not lint them. |
| **Inserted / deleted rows & columns** | Rows and columns are aligned before comparing, so inserting a row is *one* insertion, not a cascade. Formulas (including ones on *other* sheets), merges, validations, conditional formats and named ranges that correctly shifted are not reported; ones that **failed** to shift (a classic bug when editing with scripts) are called out. |
| **Formatting** | Font, size, bold/italic/underline/strike, colours (theme colours and tints resolved to `#RRGGBB`), fill, borders, number format, alignment, wrap, protection. Identical changes are grouped into ranges (`A4:D4`). |
| **Layout** | Column widths, row heights, hidden rows/columns, merges, freeze panes, conditional formats, data validations, hyperlinks, comments, tables, autofilter, tab colour, sheet visibility/protection, page orientation/paper/scale. |
| **Workbook** | Sheets added / removed / renamed (detected by content) / reordered, defined names, date system (1900/1904), images and charts (by content hash). |
| **Ignored on purpose** | Document metadata, calc chain, style-table reshuffling, shared-string order, cached formula results (opt in with `--cached-values`), view state. A load-and-save round trip through another tool diffs as "no differences". |

## Install

```sh
cargo install --locked --git https://github.com/Glizzus/xdiffy                # latest
cargo install --locked --git https://github.com/Glizzus/xdiffy --rev 82871efbc958  # an exact commit
cargo install --path .        # from a checkout; produces a single static-ish ~1 MB binary
```

No runtime dependencies. Builds on Linux, macOS and Windows.

## Usage

```text
xdiffy [diff] [OPTIONS] <OLD> <NEW>     Compare two workbooks
xdiffy show [OPTIONS] <FILE>            Dump one workbook as stable text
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
[`examples/github-workflow.yml`](examples/github-workflow.yml): it attaches
the diff to each changed workbook in the "Files changed" tab, where GitHub
otherwise shows only "Binary file not shown", and updates it on every push.

### For AI agents: a fast edit–check loop

- `xdiffy show file.xlsx` — the workbook as plain text, one cell per line, with
  formatting in braces. Far cheaper than a screenshot, far more faithful than
  raw XML.
- `xdiffy before.xlsx after.xlsx` — verify an edit did what was intended *and
  nothing else* (stale formulas and unmoved merges after a row insert show up
  immediately).
- `xdiffy -f json …` — the same diff as structured data.

## Reading the text output

```text
+ added    - removed    ~ modified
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
| `src/xlsx/` | OOXML reader (workbook, shared strings, styles + theme). Rows go through a direct scanner (`rows.rs`) that hands anything unusual to the general XML parser; large sheets are read in parallel, and the two files of a pair share the parts they have in common |
| `src/model.rs` | What a person sees: cells, resolved styles, layout |
| `src/align.rs` | Myers diff + similarity pairing for row/column alignment |
| `src/formula.rs` | Reference scanner: shared-formula expansion, shift-aware formula comparison |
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
cargo run --release --example bench            # time read / diff / render over the corpus
cargo run --release --example bench 5 a.xlsx b.xlsx   # ... or over one pair of your own
```

Pull requests are benchmarked against their base branch
([`bench.yml`](.github/workflows/bench.yml)): a phase that got more than 20%
slower is reported as a warning on the pull request, never as a failure.

The bulk of the testing is a corpus of 150 workbook pairs in
[`tests/corpus`](tests/corpus/README.md): each has a stated intent, a golden
diff, and is checked against a set of invariants. Add a case there whenever
you find a workbook xdiffy gets wrong.
