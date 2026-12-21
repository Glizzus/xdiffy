# xdiffy

A semantic, text-first diff for `.xlsx` workbooks and `.docx` documents — built
for reviewing Office **templates**: their content, styles and formatting.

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

The same command compares Word documents:

```console
$ xdiffy old.docx new.docx
--- old.docx
+++ new.docx
paragraphs: 3 changed, 2 added · table cells: 1 changed

@@ body › 1 Services @@
+ ¶7: #. Quarterly security review of the platform.

@@ body › 2 Fees @@
~ ¶9: The Client will pay a monthly fee of [-4,500-]{+4,950+} euros, invoiced in arrears.
~ table 1 R3C2: [-2-]{+1+} working [-days-]{+day+}

@@ body › 3 Term and termination @@
~ ¶11: Either party may terminate this agreement with [-30-]{+90+} days written notice.

@@ header @@
~ ¶1: Draft [-1-]{+2+} — for discussion

@@ comments (added) › Dana Reviewer on "90 days" @@
+ ¶1: Legal asked for 90 days.
```

## What it understands

### Workbooks (`.xlsx`)

| Area | Details |
|---|---|
| **Content** | Text, numbers, booleans, errors, dates (shown as ISO dates), formulas (shared formulas expanded). Text is quoted, so `"42"` and `42` are distinguishable. |
| **Template markers** | `{{ value }}` is ordinary cell text: a changed marker shows up as the cell change it is. xdiffy keeps no inventory of markers and does not lint them. |
| **Inserted / deleted rows & columns** | Rows and columns are aligned before comparing, so inserting a row is *one* insertion, not a cascade. Formulas (including ones on *other* sheets), merges, validations, conditional formats and named ranges that correctly shifted are not reported; ones that **failed** to shift (a classic bug when editing with scripts) are called out. |
| **Formatting** | Font, size, bold/italic/underline/strike, colours (theme colours and tints resolved to `#RRGGBB`), fill, borders, number format, alignment, wrap, protection. Identical changes are grouped into ranges (`A4:D4`). |
| **Layout** | Column widths, row heights, hidden rows/columns, merges, freeze panes, conditional formats, data validations, hyperlinks, comments, tables, autofilter, tab colour, sheet visibility/protection, page orientation/paper/scale. |
| **Workbook** | Sheets added / removed / renamed (detected by content) / reordered, defined names, date system (1900/1904), images and charts (by content hash). |
| **Ignored on purpose** | Document metadata, calc chain, style-table reshuffling, shared-string order, cached formula results (opt in with `--cached-values`), view state. A load-and-save round trip through another tool diffs as "no differences". |

### Documents (`.docx`)

| Area | Details |
|---|---|
| **Text** | A document is read as stories — body, headers, footers, footnotes, endnotes, comments — of paragraphs, tables and images. Paragraphs are lined up first, so an inserted paragraph is *one* insertion; a paired paragraph gets a word-level diff, `[-old-]{+new+}`. Hunks are titled by the heading they fall under. |
| **Moves** | A paragraph or table that reappears elsewhere unchanged is reported once, as moved (`> ¶9 (moved from ¶4)`), when it has at least four words. |
| **Formatting** | Effective formatting is resolved through document defaults, paragraph style, character style and direct formatting (theme fonts included), then compared on the text both versions share: `~ format ¶3 "deadline": bold off → on`. A changed style *definition* is reported once under `@@ styles @@`, not at every paragraph that uses the style. |
| **Lists** | Kind (bullet or numbered) and level. The label is not compared: inserting an item renumbers nothing. |
| **Tables** | Compared like small sheets: rows and columns are aligned, cells are addressed `R3C2`, and a changed cell gets a word-level diff. |
| **Images** | SHA-256 of the file, plus size on the page, alt text and placement (inline or floating, wrap). |
| **Tracked changes** | Read as if accepted. The summary line says how many are pending on each side. |
| **Page setup** | Paper size, orientation, margins. |
| **Ignored on purpose** | How text is cut into runs, revision ids, proofing marks, bookmarks, namespace prefixes, style and numbering ids, part names, cached results of page-number and date fields, settings and metadata. The same document saved by another program diffs as "no differences", as far as that program left it the same: LibreOffice, for one, drops the styles of comments and turns "page break before" into a page break. |

Which of the two a file is, is decided by what its archive holds, not by its
name.

## Install

Prebuilt binaries for Linux (x86_64, static), macOS (Apple silicon and Intel)
and Windows (x86_64) are attached to each
[GitHub release](https://github.com/Glizzus/xdiffy/releases). With
[mise](https://mise.jdx.dev):

```sh
mise use -g github:Glizzus/xdiffy
```

Or build from source:

```sh
cargo install --locked --git https://github.com/Glizzus/xdiffy                # latest
cargo install --locked --git https://github.com/Glizzus/xdiffy --rev baeb2b16d67d  # an exact commit
cargo install --path .        # from a checkout; produces a single static-ish ~1 MB binary
```

No runtime dependencies. Builds on Linux, macOS and Windows.

Release binaries are built for size (about 1 MB for Linux, fully static). The
static Linux build uses musl's allocator, which makes it several times slower
than the benchmark figures on very large workbooks and documents; on files of
ordinary size the difference is not noticeable. A panic in a release binary
aborts without a message.

## Usage

```text
xdiffy [diff] [OPTIONS] <OLD> <NEW>     Compare two workbooks or two documents
xdiffy show [OPTIONS] <FILE>            Dump one workbook or document as stable text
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
the diff to each changed workbook and document in the "Files changed" tab,
where GitHub otherwise shows only "Binary file not shown", and updates it on
every push.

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

For documents:

```text
+ added    - removed    ~ modified    > moved
@@ body › 2 Scope @@            the story, and the heading the changes fall under
~ ¶7: … [-old-]{+new+} …        paragraph 7 of that story (numbered as in the new file), changed words marked
> ¶9 (moved from ¶4): …         the same paragraph, elsewhere
~ format ¶3 "deadline": …       formatting of those words (of the whole paragraph when none are quoted)
~ table 1 R3C2: …               row 3, column 2 of the story's first table
+ table 1 row 5: a | b | c      a whole inserted row (or `column 2`)
~ image 1 "Logo": content …     the story's first image
```

`#.` and `•` in front of a paragraph mark a numbered or bulleted list item;
`[footnote]`, `[page break]` and the like stand for what is not text.

## Architecture

```text
.xlsx bytes ──▶ xlsx::read ──▶ model::Workbook ──▶ diff::diff ──▶ diff::WorkbookDiff ──▶ render::{text, markdown, json}
                 (zip + XML)    (format-neutral)    (align + compare)   (frontend-neutral)      (frontends)

.docx bytes ──▶ docx::read ──▶ doc_model::Document ──▶ diff::doc::diff ──▶ diff::doc::DocDiff ──▶ render::doc::{text, markdown, json}
```

| Module | Role |
|---|---|
| `src/xlsx/` | SpreadsheetML reader (workbook, shared strings, styles + theme, sheets). Large sheets are cut at row boundaries and read in parallel, and the two files of a pair share the parts they have in common |
| `src/ooxml/` | What both readers share: the zip package, relationships, a small XML tokenizer (`xml.rs`) and DOM (`dom.rs`), and telling a workbook from a document |
| `src/docx/` | WordprocessingML reader: styles and numbering resolved to effective formatting (`styles.rs`), stories walked into blocks (`body.rs`) |
| `src/model.rs` | What a person sees: cells, resolved styles, layout |
| `src/doc_model.rs` | The same for documents: stories of paragraphs (text + formatted spans), tables and images |
| `src/textdiff.rs` | Word tokens, similarity, and the word-level diff inside a paragraph or cell |
| `src/align.rs` | Myers diff + similarity pairing for row/column alignment |
| `src/formula.rs` | Reference scanner: shared-formula expansion, shift-aware formula comparison |
| `src/diff/` | The diff engines and their serialisable result types (`mod.rs` workbooks, `doc.rs` documents) |
| `src/render/` | Frontends. Each consumes the same `WorkbookDiff` (or `DocDiff`); adding one (HTML, SARIF, …) touches nothing else |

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

Documents:

- `.docx` / `.docm` / `.dotx` only (no legacy `.doc`, no `.odt`).
- Tracked changes are read as accepted; who changed what is not shown, only
  how many changes are pending.
- Images are compared by SHA-256, size, alt text and placement: a re-encoded
  picture that looks the same counts as changed.
- Cell merges, borders, shading and column widths of tables are not compared;
  only the text and formatting inside the cells are. A table style's font and
  spacing are applied to that text, its conditional parts (first row, banding)
  are not.
- List labels are not computed, so a changed number format or start value is
  not reported.
- Charts, SmartArt and embedded objects are not inspected; equations are read
  as their text.
- Short paragraphs pair less readily: under six words, two versions must share
  more than half their words, or they are shown as one removal and one addition.

## Development

```sh
cargo test            # unit tests, end-to-end tests, CLI tests and the corpus
cargo clippy --all-targets
cargo fmt
cargo run --release --example bench            # time read / diff / render over the workbooks of the corpus
cargo run --release --example bench 30 docx    # ... over its documents
cargo run --release --example bench 5 large    # ... over one large generated pair (large-docx for documents)
cargo run --release --example bench 5 a.docx b.docx   # ... or over one pair of your own
```

Pull requests are benchmarked against their base branch
([`bench.yml`](.github/workflows/bench.yml)): a phase that got more than 20%
slower is reported as a warning on the pull request, never as a failure.

The bulk of the testing is a corpus of 150 workbook pairs and 258 document
pairs in [`tests/corpus`](tests/corpus/README.md): each has a stated intent, a
golden diff, and is checked against a set of invariants. Add a case there
whenever you find a file xdiffy gets wrong.
