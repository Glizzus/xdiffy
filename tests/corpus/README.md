# xdiffy test corpus

150 pairs of workbooks and 258 pairs of Word documents, each with a stated
intent and a golden diff, plus a handful of invalid files. `cargo test --test corpus` runs all of it; no Python
is needed to run the tests, only to regenerate the fixtures.

```text
tests/corpus/
  generate.py                  defines every workbook case; writes the .xlsx files and case.json
  docx_cases.py                defines every document case (docx-*); writes the .docx files and case.json
  cases/<name>/old.xlsx        the pair (old.docx / new.docx in the docx-* cases)
  cases/<name>/new.xlsx
  cases/<name>/case.json       description, args, strings the diff must / must not contain
  cases/<name>/expected.txt    golden text output of `xdiffy old.xlsx new.xlsx`
  real/                        documents saved by Word and LibreOffice, used by the docx-real-* cases
  invalid/                     files that must be rejected, and the error each must produce
```

## What is covered

| Prefix | Cases | What it pins down |
|---|---:|---|
| `content-` | 19 | Text, numbers, booleans, errors, dates, formulas; type changes; unicode, escapes, clipping; cached values |
| `braces-` | 8 | `{{ value }}` markers are plain cell text: renamed, added, removed, respaced, unbalanced, moved; never inventoried or linted |
| `structure-` | 25 | Rows/columns inserted, deleted, appended, moved, duplicated; formulas, merges and cross-sheet references that did or did not follow |
| `format-` | 21 | Fonts, fills, borders, number formats, alignment, protection, theme colours, rich text; grouping into ranges; id reshuffles |
| `layout-` | 26 | Widths, heights, hidden lines, merges, freeze panes, validations, conditional formats, hyperlinks, comments, names, page setup |
| `workbook-` | 15 | Sheets added, removed, renamed, reordered, hidden, filtered; added/deleted files; images |
| `reader-` | 14 | Different XML encodings of the *same* workbook (shared vs inline strings, shared formulas, namespace prefixes, missing addresses, date systems…) |
| `regress-` | 19 | Bugs found by adversarial testing, one case each |
| `scenario-` | 3 | Realistic multi-change template revisions |

Two fixture sources are used on purpose: **openpyxl** (what scripts and most
tools write) and **hand-written OOXML** (shapes only Excel writes: shared
formulas, theme colours with tints, cached values, rich-text runs).

### Documents

| Prefix | Cases | What it pins down |
|---|---:|---|
| `docx-content-` | 32 | Words replaced, added, removed; numbers, punctuation, case, whitespace; paragraphs added, removed, rewritten; breaks, fields, hyperlink text, equations; clipping of long paragraphs; added/deleted files |
| `docx-structure-` | 21 | Paragraphs moved, swapped, split, merged, duplicated; blocks inserted next to edits; hunks titled by heading and subheading; what is too short to be called a move |
| `docx-format-` | 41 | Bold, italic, underline, strike, font, size, colour, highlight, shading, caps, super/subscript, links; alignment, indents, spacing; paragraph and character styles applied or redefined; document defaults; page setup; `--no-style`, `--no-layout`, `--content-only` |
| `docx-list-` | 14 | Items added, removed, edited, moved, demoted; bullets to numbers; paragraph to item and back; lists set through a style |
| `docx-table-` | 28 | Cells edited; rows and columns added and removed, rows reordered; tables added, removed, moved; blank template rows; nested tables; formatting inside cells |
| `docx-image-` | 16 | Replaced, resized, added, removed; alt text; inline to floating, wrap; linked and legacy VML pictures; images in cells |
| `docx-header-` | 15 | Headers and footers edited, added, removed; first-page and even-page variants and the switches that show them; per-section headers |
| `docx-note-` | 9 | Footnotes and endnotes added, removed, edited, renumbered |
| `docx-comment-` | 7 | Comments added, removed, edited, replied to; the commented text edited |
| `docx-tracked-` | 13 | Pending insertions, deletions, moves and formatting changes, against the original and against the accepted result |
| `docx-reader-` | 35 | Different encodings of the *same* document, all of which must show no differences: run splits, revision ids, proofing marks and bookmarks, namespace prefixes, Strict Open XML, style vs direct formatting, flattened style chains, theme fonts, renumbered ids, renamed parts, alternate content, volatile fields, table style vs direct formatting, inherited vs repeated section headers… |
| `docx-real-` | 24 | Files saved by Microsoft Word and by LibreOffice: re-saved by python-docx and, the Word ones, by LibreOffice (no differences), and edited |
| `docx-scenario-` | 3 | Realistic revisions: a contract, a restructured report, a rebranded template |

The documents in `docx_cases.py` are **hand-written WordprocessingML**, shaped
the way Word writes it. The `docx-real-` cases start from files that Word and
LibreOffice themselves saved; where they came from is in
[`real/README.md`](real/README.md).

## What the test checks for every case

1. **Intent** — each `expect` string appears in the text diff and no `absent`
   string does. These are written by hand in `generate.py`; they say what the
   case is *for* and do not depend on the golden file.
2. **Golden output** — the full text diff equals `expected.txt`.
3. **Invariants** that hold for any pair:
   - a workbook diffed against itself is identical;
   - the reverse diff mirrors the forward one (added ↔ removed, inserted ↔ deleted);
   - the summary counts match the changes actually listed;
   - JSON output parses; Markdown is well-formed and fits a GitHub comment;
   - `show` renders both workbooks.

   Documents get the same set, and two more: a file is recognised as a
   document from its contents alone, and reading it twice gives the same
   result.

## Known bugs

A case can carry `known_bug="why"`. Such a case documents behaviour that is
wrong today: the test requires it to *fail* its expectations and tells you to
remove the marker once it starts passing. Current ones:

| Case | Gap |
|---|---|
| `regress-array-formula` | Array formulas are read as ordinary formulas |
| `regress-header-footer` | Print headers/footers and margins are not read |
| `regress-sheet-rename-follows-in-formulas` | Formulas that follow a sheet rename are reported as changed |

## Adding or changing a case

```sh
python -m venv .venv && .venv/bin/pip install openpyxl     # once
.venv/bin/python tests/corpus/generate.py                  # rewrite fixtures (byte-stable)
python3 tests/corpus/docx_cases.py                         # ... or only the documents: needs no library
cargo test --test corpus                                   # new case fails: no expected.txt
XDIFFY_BLESS=1 cargo test --test corpus                    # write goldens for cases whose intent holds
git diff tests/corpus                                      # READ the new expected.txt before committing
```

- Add a `case(name, description, old, new, expect=[…], absent=[…], args=[…])`
  call to `generate.py`. Use `inv(...)`/`book(...)` for openpyxl fixtures and
  `raw(...)` for literal XML.
- For a document, add the `case(...)` call to `docx_cases.py` instead (the
  `docx-` prefix is added for you). `doc(...)`/`note(...)` build a document
  from paragraphs; `P`, `R`, `H`, `TBL`, `IMG` and friends write the XML.
- Blessing never writes a golden for a case whose `expect`/`absent` fail, so a
  golden cannot silently enshrine output that contradicts the stated intent.
- `XDIFFY_CASE=structure cargo test --test corpus` runs a subset.
- When output changes on purpose (wording, ordering), re-bless and review the
  diff of the `expected.txt` files — that diff *is* the review.
