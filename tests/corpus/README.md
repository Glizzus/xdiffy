# xdiffy test corpus

150 pairs of workbooks, each with a stated intent and a golden diff, plus a
handful of invalid files. `cargo test --test corpus` runs all of it; no Python
is needed to run the tests, only to regenerate the fixtures.

```text
tests/corpus/
  generate.py                  defines every case; writes the .xlsx files and case.json
  cases/<name>/old.xlsx        the pair
  cases/<name>/new.xlsx
  cases/<name>/case.json       description, args, strings the diff must / must not contain
  cases/<name>/expected.txt    golden text output of `xdiffy old.xlsx new.xlsx`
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
cargo test --test corpus                                   # new case fails: no expected.txt
XDIFFY_BLESS=1 cargo test --test corpus                    # write goldens for cases whose intent holds
git diff tests/corpus                                      # READ the new expected.txt before committing
```

- Add a `case(name, description, old, new, expect=[…], absent=[…], args=[…])`
  call to `generate.py`. Use `inv(...)`/`book(...)` for openpyxl fixtures and
  `raw(...)` for literal XML.
- Blessing never writes a golden for a case whose `expect`/`absent` fail, so a
  golden cannot silently enshrine output that contradicts the stated intent.
- `XDIFFY_CASE=structure cargo test --test corpus` runs a subset.
- When output changes on purpose (wording, ordering), re-bless and review the
  diff of the `expected.txt` files — that diff *is* the review.
