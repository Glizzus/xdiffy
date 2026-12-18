#!/usr/bin/env python3
"""Generate the xdiffy test corpus.

    python tests/corpus/generate.py            # (re)write every case
    python tests/corpus/generate.py structure  # only cases whose name contains "structure"

Requires openpyxl. Output is byte-stable (fixed timestamps), so regenerating
does not churn git. Each case is a directory under cases/ holding:

    old.xlsx, new.xlsx   the pair to compare
    case.json            intent: description, CLI-ish args, strings that must /
                         must not appear in the text diff
    expected.txt         golden text output (written by the Rust test with
                         XDIFFY_BLESS=1, never by this script)

Two kinds of fixtures:
  * openpyxl-authored workbooks: realistic files as scripts and many tools write them
  * raw OOXML ("raw(...)"): XML shapes Excel itself writes but openpyxl does not
    (shared formulas, theme colours with tints, cached values, inline strings ...)
"""
import datetime, io, json, os, shutil, sys, zipfile

import openpyxl
from openpyxl.comments import Comment
from openpyxl.formatting.rule import CellIsRule
from openpyxl.styles import Alignment, Border, Font, PatternFill, Protection, Side
from openpyxl.workbook.defined_name import DefinedName
from openpyxl.worksheet.datavalidation import DataValidation

HERE = os.path.dirname(os.path.abspath(__file__))
CASES = os.path.join(HERE, "cases")
INVALID = os.path.join(HERE, "invalid")
STAMP = (2020, 1, 1, 0, 0, 0)
CORE = (
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
    '<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" '
    'xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/" '
    'xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><dc:creator>xdiffy corpus</dc:creator>'
    '<dcterms:created xsi:type="dcterms:W3CDTF">2020-01-01T00:00:00Z</dcterms:created></cp:coreProperties>'
)

REGISTRY = []


def normalise(data: bytes) -> bytes:
    """Re-zip with fixed timestamps and fixed core properties."""
    src = zipfile.ZipFile(io.BytesIO(data))
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as dst:
        for name in src.namelist():
            body = CORE.encode() if name == "docProps/core.xml" else src.read(name)
            info = zipfile.ZipInfo(name, date_time=STAMP)
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = 0o644 << 16
            dst.writestr(info, body)
    return out.getvalue()


def book(build) -> bytes:
    """An openpyxl workbook with one sheet named "Sheet", customised by build(wb, ws)."""
    wb = openpyxl.Workbook()
    ws = wb.active
    ws.title = "Sheet"
    build(wb, ws)
    buf = io.BytesIO()
    wb.save(buf)
    return normalise(buf.getvalue())


def case(name, description, old, new, expect=(), absent=(), args=(), known_bug=None):
    """known_bug: why xdiffy currently gets this case wrong. The test then
    requires the case to FAIL its expectations, and complains once it passes."""
    REGISTRY.append(dict(name=name, description=description, old=old, new=new, expect=list(expect), absent=list(absent),
                         args=list(args), known_bug=known_bug))


NO_DIFF = dict(expect=["no differences"], absent=["@@"])

# --------------------------------------------------------------------------
# A small invoice template used by most cases.

ITEMS = [("Widget", 2, 9.5), ("Gadget", 1, 20), ("Gizmo", 5, 3.25), ("Doohickey", 3, 7)]


def invoice(ws, items=ITEMS, top=0, sku=False, title="Invoice {{ invoice.number }}", customer="{{ customer.name }}", total=None):
    """Lay out the template. `top` shifts everything down, `sku` adds a column B.
    Formulas are written the way Excel would leave them after such a shift."""
    cols = ["Item"] + (["SKU"] if sku else []) + ["Qty", "Price", "Total"]
    q, p, t = (3, 4, 5) if sku else (2, 3, 4)
    L = openpyxl.utils.get_column_letter
    ws.cell(1 + top, 1, title)
    ws.cell(2 + top, 1, "Customer")
    ws.cell(2 + top, 3 if sku else 2, customer)
    for i, h in enumerate(cols):
        ws.cell(4 + top, i + 1, h)
    r = first = 5 + top
    for name, qty, price in items:
        ws.cell(r, 1, name)
        if sku:
            ws.cell(r, 2, "SKU-" + name[:3].upper())
        ws.cell(r, q, qty)
        ws.cell(r, p, price)
        ws.cell(r, t, f"={L(q)}{r}*{L(p)}{r}")
        r += 1
    ws.cell(r + 1, p, "Total")
    ws.cell(r + 1, t, total or f"=SUM({L(t)}{first}:{L(t)}{r - 1})")
    return r + 1  # row of the total


def inv(tweak=None, **kw):
    def build(wb, ws):
        invoice(ws, **kw)
        if tweak:
            tweak(wb, ws)
    return book(build)


def with_items(items, **kw):
    return inv(items=items, **kw)


# --------------------------------------------------------------------------
# Raw OOXML builder

NS = 'xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"'
REL = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"

PLAIN_STYLES = (
    f'<styleSheet {NS}><fonts count="1"><font><sz val="11"/><color theme="1"/><name val="Calibri"/></font></fonts>'
    '<fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills>'
    '<borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders>'
    '<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>'
    '<cellXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/></cellXfs></styleSheet>'
)


def styles(fonts="", fills="", xfs="", numfmts="", dxfs=""):
    """styles.xml with extra fonts/fills (ids start at 1 / 2) and extra cellXfs (ids start at 1)."""
    nf = f"<numFmts>{numfmts}</numFmts>" if numfmts else ""
    return (
        f'<styleSheet {NS}>{nf}<fonts><font><sz val="11"/><color theme="1"/><name val="Calibri"/></font>{fonts}</fonts>'
        f'<fills><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill>{fills}</fills>'
        '<borders><border><left/><right/><top/><bottom/><diagonal/></border></borders>'
        '<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>'
        f'<cellXfs><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/>{xfs}</cellXfs>'
        f'<dxfs>{dxfs}</dxfs></styleSheet>'
    )


THEME = (
    '<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="Office"><a:themeElements><a:clrScheme name="Office">'
    '<a:dk1><a:sysClr val="windowText" lastClr="000000"/></a:dk1><a:lt1><a:sysClr val="window" lastClr="FFFFFF"/></a:lt1>'
    '<a:dk2><a:srgbClr val="44546A"/></a:dk2><a:lt2><a:srgbClr val="E7E6E6"/></a:lt2>'
    '<a:accent1><a:srgbClr val="4472C4"/></a:accent1><a:accent2><a:srgbClr val="ED7D31"/></a:accent2>'
    '<a:accent3><a:srgbClr val="A5A5A5"/></a:accent3><a:accent4><a:srgbClr val="FFC000"/></a:accent4>'
    '<a:accent5><a:srgbClr val="5B9BD5"/></a:accent5><a:accent6><a:srgbClr val="70AD47"/></a:accent6>'
    '<a:hlink><a:srgbClr val="0563C1"/></a:hlink><a:folHlink><a:srgbClr val="954F72"/></a:folHlink>'
    '</a:clrScheme></a:themeElements></a:theme>'
)


def raw(sheets, sst=None, styles_xml=PLAIN_STYLES, workbook_pr="", defined="", parts=None, absolute_targets=False,
        workbook_path="xl/workbook.xml", sheet_attrs=None) -> bytes:
    """Assemble an .xlsx from literal XML. `sheets` is [(name, worksheet_xml)];
    worksheet_xml is a complete <worksheet> document. `sst` is a list of <si> inner XML."""
    wb_dir = workbook_path.rsplit("/", 1)[0]
    files = {}
    overrides = [f'<Override PartName="/{workbook_path}" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>']
    rels, sheet_tags = [], []
    for i, (name, xml) in enumerate(sheets, 1):
        path = f"{wb_dir}/worksheets/sheet{i}.xml"
        files[path] = xml
        overrides.append(f'<Override PartName="/{path}" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>')
        target = f"/{path}" if absolute_targets else f"worksheets/sheet{i}.xml"
        rels.append(f'<Relationship Id="rId{i}" Type="{REL}/worksheet" Target="{target}"/>')
        extra = (sheet_attrs or {}).get(name, "")
        sheet_tags.append(f'<sheet name="{name}" sheetId="{i}" r:id="rId{i}"{extra}/>')
    n = len(sheets)
    files[f"{wb_dir}/styles.xml"] = styles_xml
    rels.append(f'<Relationship Id="rId{n + 1}" Type="{REL}/styles" Target="{"/" + wb_dir + "/" if absolute_targets else ""}styles.xml"/>')
    files[f"{wb_dir}/theme/theme1.xml"] = THEME
    rels.append(f'<Relationship Id="rId{n + 2}" Type="{REL}/theme" Target="theme/theme1.xml"/>')
    if sst is not None:
        files[f"{wb_dir}/sharedStrings.xml"] = f'<sst {NS}>' + "".join(f"<si>{s}</si>" for s in sst) + "</sst>"
        rels.append(f'<Relationship Id="rId{n + 3}" Type="{REL}/sharedStrings" Target="sharedStrings.xml"/>')
    names = f"<definedNames>{defined}</definedNames>" if defined else ""
    files[workbook_path] = f'<workbook {NS}>{workbook_pr}<sheets>{"".join(sheet_tags)}</sheets>{names}</workbook>'
    wb_file = workbook_path.rsplit("/", 1)[1]
    files[f"{wb_dir}/_rels/{wb_file}.rels"] = f'<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{"".join(rels)}</Relationships>'
    files["_rels/.rels"] = (
        '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
        f'<Relationship Id="rId1" Type="{REL}/officeDocument" Target="{workbook_path}"/></Relationships>'
    )
    files["[Content_Types].xml"] = (
        '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
        '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
        '<Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/>'
        + "".join(overrides) + "</Types>"
    )
    for k, v in (parts or {}).items():
        files[k] = v
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as z:
        for name in sorted(files):
            info = zipfile.ZipInfo(name, date_time=STAMP)
            info.compress_type = zipfile.ZIP_DEFLATED
            body = files[name]
            z.writestr(info, body if isinstance(body, bytes) else '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n' + body)
    return out.getvalue()


def sheet(data, before="", after="", prefix=""):
    """<worksheet> around <sheetData>. `prefix` (e.g. "x") namespaces every element."""
    if prefix:
        ns = f'xmlns:{prefix}="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="{REL}"'
        return f"<{prefix}:worksheet {ns}>{before}<{prefix}:sheetData>{data}</{prefix}:sheetData>{after}</{prefix}:worksheet>"
    return f"<worksheet {NS}>{before}<sheetData>{data}</sheetData>{after}</worksheet>"


# ==========================================================================
# content
# ==========================================================================

case("content-identical-rebuild", "The same workbook built twice: nothing to report.", inv(), inv(), **NO_DIFF)


def set_(addr, value):
    return lambda wb, ws: ws.__setitem__(addr, value)


case("content-text-edit", "One text cell edited.", inv(), inv(set_("A5", "Widget Pro")),
     expect=['~ A5: "Widget" → "Widget Pro"', "cells: 1 changed"], absent=["format", "placeholders"])
case("content-number-edit", "One number edited.", inv(), inv(set_("B5", 3)), expect=["~ B5: 2 → 3"])
case("content-number-becomes-text", "Number 2 replaced by the text \"2\": quoting makes the type change visible.",
     inv(), inv(set_("B5", "2")), expect=['~ B5: 2 → "2"'])


def scalars(flag, err, n):
    def f(wb, ws):
        ws["F1"], ws["F2"], ws["F3"] = flag, err, n
    return f


case("content-bool-error-float", "Booleans, error values and a float.", inv(scalars(True, "#N/A", 0.1)), inv(scalars(False, "#DIV/0!", -1234.5678)),
     expect=["~ F1: TRUE → FALSE", "~ F2: #N/A → #DIV/0!", "~ F3: 0.1 → -1234.5678"])


def dates(d, dt):
    def f(wb, ws):
        ws["F1"], ws["F2"] = d, dt
    return f


case("content-dates", "Date and datetime cells are shown as ISO dates, not serial numbers.",
     inv(dates(datetime.date(2024, 1, 15), datetime.datetime(2024, 1, 15, 9, 30))),
     inv(dates(datetime.date(2024, 2, 1), datetime.datetime(2024, 1, 15, 17, 45))),
     expect=["~ F1: 2024-01-15 → 2024-02-01", "~ F2: 2024-01-15 09:30:00 → 2024-01-15 17:45:00"], absent=["format"])
case("content-cell-added", "A value typed into an empty cell.", inv(), inv(set_("F3", "note")), expect=['+ F3: "note"', "cells: 1 added"])
case("content-cell-cleared", "A value deleted.", inv(set_("F3", "note")), inv(), expect=['- F3: "note"', "cells: 1 removed"])
case("content-formula-edit", "A formula changed.", inv(), inv(set_("D5", "=B5*C5*1.2")), expect=["~ D5: =B5*C5 → =B5*C5*1.2"])
case("content-formula-to-value", "A formula replaced by a hard-coded number.", inv(), inv(set_("D5", 19)), expect=["~ D5: =B5*C5 → 19"])
case("content-value-to-formula", "A hard-coded number replaced by a formula.", inv(set_("B5", 2)), inv(set_("B5", "=1+1")), expect=["~ B5: 2 → =1+1"])


def cached(v):
    return raw([("Sheet", sheet(f'<row r="1"><c r="A1"><v>2</v></c><c r="B1"><f>A1*2</f><v>{v}</v></c></row>'))])


case("content-cached-value-ignored", "Only the cached result of a formula differs (e.g. recalculation): ignored by default.",
     cached(4), cached(6), **NO_DIFF)
case("content-cached-value-opt-in", "Same pair with --cached-values: the cached result is compared and shown.",
     cached(4), cached(6), args=["--cached-values"], expect=["~ B1: =A1*2 (=4) → =A1*2 (=6)"])
case("content-unicode", "Accents, CJK and emoji survive intact.",
     inv(set_("F1", "Ünïcödé 日本語 🎉 naïve")), inv(set_("F1", "Ünïcödé 日本語 🚀 naïve")),
     expect=['~ F1: "Ünïcödé 日本語 🎉 naïve" → "Ünïcödé 日本語 🚀 naïve"'])
case("content-escapes", "Newlines, tabs, quotes, pipes and backticks are escaped, one cell stays one line.",
     inv(set_("F1", 'line1\nline2\t"quoted" a|b `code`')), inv(set_("F1", 'line1\nline2\t"quoted" a|b `CODE`')),
     expect=['"line1\\nline2\\t\\"quoted\\" a|b `code`"'])
LONG = "Lorem ipsum dolor sit amet, consectetur adipiscing elit. " * 12
case("content-long-text-clipped", "A 700-character cell with one word changed near the end is clipped around the difference.",
     inv(set_("F1", LONG + "The END.")), inv(set_("F1", LONG + "The FINISH.")), expect=["…", "END", "FINISH"])
case("content-trailing-whitespace", "A trailing space is a real (and easy to miss) change.",
     inv(), inv(set_("A5", "Widget ")), expect=['~ A5: "Widget" → "Widget "'])
case("content-case-change", "Case-only change.", inv(), inv(set_("A5", "WIDGET")), expect=['~ A5: "Widget" → "WIDGET"'])
case("content-empty-string-is-empty", "A cell holding an empty string is the same as no cell.",
     inv(), inv(set_("F1", "")), **NO_DIFF)

# ==========================================================================
# templates
# ==========================================================================

case("template-placeholder-renamed", "A placeholder renamed in place.", inv(), inv(customer="{{ customer.display_name }}"),
     expect=['~ B2: "{{ customer.name }}" → "{{ customer.display_name }}"', "- {{ customer.name }}  (Sheet!B2)", "+ {{ customer.display_name }}  (Sheet!B2)", "placeholders: +1 -1"])
case("template-placeholder-added", "A new placeholder in a new cell.", inv(), inv(set_("B3", "{{ customer.email }}")),
     expect=['+ B3: "{{ customer.email }}"', "+ {{ customer.email }}  (Sheet!B3)"], absent=["- {{"])
case("template-placeholder-removed", "A placeholder replaced by literal text.", inv(), inv(customer="ACME Ltd"),
     expect=["- {{ customer.name }}  (Sheet!B2)", '"ACME Ltd"'], absent=["+ {{"])
case("template-whitespace-only", "{{customer.name}} vs {{ customer.name }}: the cell text changed, the placeholder inventory did not.",
     inv(customer="{{customer.name}}"), inv(), expect=['~ B2: "{{customer.name}}" → "{{ customer.name }}"'], absent=["@@ placeholders @@"])
case("template-placeholder-moved", "A placeholder moved to another cell: still the same set of placeholders.",
     inv(), inv(lambda wb, ws: (ws.__setitem__("B2", None), ws.__setitem__("C2", "{{ customer.name }}"))),
     expect=["- B2:", "+ C2:"], absent=["@@ placeholders @@"])
case("template-reused-placeholder", "An existing placeholder used in a second cell is not a new placeholder.",
     inv(), inv(set_("F1", "Dear {{ customer.name }},")), expect=["+ F1:"], absent=["@@ placeholders @@"])
case("template-filter-changed", "A filter added inside the braces is a different tag.",
     inv(set_("F1", "{{ total }}")), inv(set_("F1", "{{ total | currency }}")), expect=["- {{ total }}", "+ {{ total | currency }}"])


def loop(wb, ws):
    ws.insert_rows(5)
    ws["A5"] = "{% for item in items %}"
    ws["A6"], ws["B6"], ws["C6"], ws["D6"] = "{{ item.name }}", "{{ item.qty }}", "{{ item.price }}", "=B6*C6"
    ws["A7"] = "{% endfor %}"


case("template-loop-block", "Static rows replaced by a {% for %} block.",
     inv(items=ITEMS[:1]), book(lambda wb, ws: (invoice(ws, items=[("x", 1, 1)]), ws.delete_rows(5), loop(wb, ws))),
     expect=["+ {% for item in items %}", "+ {% endfor %}", "+ {{ item.name }}"])
case("template-brace-typo-introduced", "A closing brace dropped: flagged as a warning.", inv(), inv(customer="{{ customer.name }"),
     expect=["! Sheet!B2: opening {{ without closing }}", "- {{ customer.name }}"])
case("template-brace-typo-preexisting", "The typo was already there; an unrelated edit must not re-raise it.",
     inv(customer="{{ customer.name }"), inv(set_("A5", "Widget Pro"), customer="{{ customer.name }"), expect=["~ A5:"], absent=["\n! "])
case("template-brace-typo-fixed", "Fixing a typo raises no warning and shows the placeholder as added.",
     inv(customer="{{ customer.name }"), inv(), expect=["+ {{ customer.name }}"], absent=["\n! "])
case("template-stray-closing-braces", "Closing braces without an opening.", inv(), inv(set_("F1", "total }}")), expect=["! Sheet!F1: closing }} without opening {{"])
case("template-empty-placeholder", "{{ }} with nothing inside.", inv(), inv(set_("F1", "{{ }}")), expect=["! Sheet!F1: empty placeholder"])
case("template-nested-braces", "A second {{ before the first is closed.", inv(), inv(set_("F1", "{{ a {{ b }}")), expect=["! Sheet!F1: nested or unclosed"])
case("template-single-braces-are-text", "Single braces are ordinary text: no warning, no placeholder.",
     inv(set_("F1", "{name}")), inv(set_("F1", "{full_name}")), expect=['~ F1: "{name}" → "{full_name}"'], absent=["\n! ", "@@ placeholders @@"])
case("template-placeholder-in-formula", "A placeholder embedded in a formula string is still inventoried.",
     inv(), inv(set_("F1", '="Total: "&"{{ grand_total }}"')), expect=["+ {{ grand_total }}  (Sheet!F1)"], absent=["\n! "])
case("template-comment-tag", "{# comments #} are not placeholders.", inv(), inv(set_("F1", "{# reviewer note #}")), expect=["+ F1:"], absent=["@@ placeholders @@", "\n! "])

# ==========================================================================
# structure: inserted / deleted rows and columns
# ==========================================================================

NEW = ("Sprocket", 4, 1.5)
MID = ITEMS[:2] + [NEW] + ITEMS[2:]

case("structure-row-inserted-middle", "A row inserted the way Excel does it (formulas below adjusted): exactly one insertion, no other noise.",
     inv(), with_items(MID), expect=["rows inserted: 7", '+ row 7: A7 "Sprocket"', "rows: +1"], absent=["\n~ ", "\n- "])
case("structure-row-deleted-middle", "The reverse: one deleted row.",
     with_items(MID), inv(), expect=["rows deleted: 7", '- row 7: A7 "Sprocket"', "rows: -1"], absent=["\n~ ", "\n+ "])
case("structure-row-inserted-top", "A blank row inserted above everything.", inv(), inv(top=1), expect=["rows inserted: 1"], absent=["\n~ ", "\n- "])
case("structure-rows-inserted-top-with-content", "Two rows with content inserted at the very top.",
     inv(), inv(lambda wb, ws: (ws.__setitem__("A1", "CONFIDENTIAL"), ws.__setitem__("B1", "draft"), ws.__setitem__("A2", "v2"), ws.__setitem__("B2", "internal")), top=2),
     expect=["rows inserted: 1-2", '+ row 1: A1 "CONFIDENTIAL"'], absent=["\n~ "])
case("structure-row-appended", "A footer row with several cells added below the data.",
     inv(), inv(lambda wb, ws: (ws.__setitem__("A12", "Thanks"), ws.__setitem__("B12", "for"), ws.__setitem__("C12", "ordering"))),
     expect=['+ row 12: A12 "Thanks" | B12 "for" | C12 "ordering"'], absent=["\n~ "])
case("structure-single-cell-appended", "One stray cell below the data reads as a cell, not as an inserted row.",
     inv(), inv(set_("A12", "Thanks")), expect=['+ A12: "Thanks"'], absent=["rows inserted"])
case("structure-insert-and-delete", "One row deleted and two inserted elsewhere.",
     inv(), with_items([ITEMS[0], ("Alpha", 1, 1), ITEMS[2], ("Beta", 2, 2), ITEMS[3]]),
     expect=["Alpha", "Beta", "Gadget"], absent=["Widget", "Doohickey"])
case("structure-insert-next-to-edit", "A row inserted directly above a row whose quantity was edited.",
     inv(), with_items(ITEMS[:2] + [NEW, ("Gizmo", 6, 3.25)] + ITEMS[3:]),
     expect=["rows inserted: 7", "~ B8 (was B7): 5 → 6"], absent=["\n- "])
DUP = [("same", 1, 1)] * 8
case("structure-duplicate-rows", "Eight identical rows become nine: one insertion, not eight edits.",
     with_items(DUP, total="=1+1"), with_items(DUP + [("same", 1, 1)], total="=1+1"), expect=["rows: +1"], absent=["\n~ ", "\n- "])
case("structure-all-rows-deleted", "Every item row removed.", inv(), with_items([]), expect=["rows: -4"], absent=["+ row"])
case("structure-row-moved", "A row cut and pasted elsewhere shows as one deletion plus one insertion.",
     inv(), with_items([ITEMS[2], ITEMS[0], ITEMS[1], ITEMS[3]]), expect=["Gizmo", "rows: +1 -1"])
MANY = [(f"Item {i}", i, 1.0) for i in range(1, 41)]
case("structure-table-grows", "Forty rows appended to a table.", inv(), with_items(ITEMS + MANY), expect=["rows: +40", "rows inserted: 9-48"], absent=["- row"])
case("structure-column-inserted", "A column inserted the way Excel does it: one insertion, formulas to its right adjusted silently.",
     inv(), inv(sku=True), expect=["columns inserted: B", '+ column B: B4 "SKU"', "columns: +1"], absent=["\n~ ", "\n- "])
case("structure-column-deleted", "The reverse: one deleted column.", inv(sku=True), inv(), expect=["columns deleted: B", "columns: -1"], absent=["\n~ ", "\n+ "])
case("structure-row-and-column-inserted", "A row and a column inserted in the same edit.",
     inv(), with_items(MID, sku=True), expect=["rows inserted: 7", "columns inserted: B"], absent=["\n~ "])
case("structure-no-align", "The same row insertion with --no-align: a plain cell-by-cell comparison cascades.",
     inv(), with_items(MID), args=["--no-align"], expect=["~ A7:"], absent=["rows inserted"])


def stale_insert(wb, ws):
    ws.insert_rows(7)  # openpyxl moves cells but adjusts nothing else
    ws["A7"], ws["B7"], ws["C7"], ws["D7"] = "Sprocket", 4, 1.5, "=B7*C7"


case("structure-stale-formulas", "A script inserted a row without adjusting formulas: every formula below now points at the wrong cells.",
     inv(), inv(stale_insert), expect=["rows inserted: 7", "~ D8 (was D7): =B7*C7  (text unchanged, but its references were not adjusted for the shifted rows/columns)", "D11 (was D10): =SUM(D5:D8)"])
case("structure-sum-not-extended", "Row inserted correctly, except the total still sums the old range.",
     inv(), with_items(MID, total="=SUM(D5:D8)"), expect=["~ D11 (was D10): =SUM(D5:D8)  (text unchanged"])
case("structure-reference-to-deleted-row", "A formula pointed at a row that was deleted and is now #REF!.",
     with_items(MID, total="=D7*2"), inv(total="=#REF!*2"), expect=["rows deleted: 7", "=D7*2 → =#REF!*2"])
case("structure-absolute-references", "Absolute references shift with inserted rows too ($B$6 → $B$7 is not a change).",
     inv(set_("F1", "=$B$8+B$8+$B8")), with_items(MID, tweak=set_("F1", "=$B$9+B$9+$B9")), expect=["rows inserted: 7"], absent=["\n~ "])
case("structure-reference-lookalikes", "Strings and names that merely look like cell references are left alone when rows shift.",
     inv(set_("F1", '=LOG10(B8)&"B8"&TAXES2024')), with_items(MID, tweak=set_("F1", '=LOG10(B9)&"B8"&TAXES2024')), expect=["rows inserted: 7"], absent=["\n~ "])


def summary_sheet(ref):
    def f(wb, ws):
        s = wb.create_sheet("Summary")
        s["A1"], s["B1"] = "Grand total", f"=Sheet!{ref}"
        s["A2"], s["B2"] = "Quoted", f"='Sheet'!{ref}*2"
    return f


case("structure-cross-sheet-references", "Another sheet refers to a cell that moved down a row; Excel rewrites that reference, so it is not a change.",
     inv(summary_sheet("D10")), with_items(MID, tweak=summary_sheet("D11")), expect=["rows inserted: 7"], absent=["Summary", "\n~ "])
case("structure-cross-sheet-stale", "Another sheet still points at the old address after a row was inserted: now it reads the wrong cell.",
     inv(summary_sheet("D10")), with_items(MID, tweak=summary_sheet("D10")), expect=["@@ sheet: Summary @@", "=Sheet!D10"])


def merged_footer(row):
    def f(wb, ws):
        ws.cell(row, 1, "Thank you for your business")
        ws.merge_cells(start_row=row, start_column=1, end_row=row, end_column=4)
    return f


case("structure-merge-follows-rows", "A merged footer below an inserted row moves with it: not a layout change.",
     inv(merged_footer(12)), with_items(MID, tweak=merged_footer(13)), expect=["rows inserted: 7"], absent=["merge", "\n~ "])
case("structure-merge-left-behind", "The row moved but the merge stayed where it was.",
     inv(merged_footer(12)), with_items(MID, tweak=lambda wb, ws: (ws.cell(13, 1, "Thank you for your business"), ws.merge_cells("A12:D12"))),
     expect=["~ merge A12:D12  (did not move with the shifted rows/columns; the cells it covered are now at A13:D13)"])

# ==========================================================================
# formatting
# ==========================================================================


def style_range(rng, **kw):
    def f(wb, ws):
        for row in ws[rng]:
            for c in row:
                for k, v in kw.items():
                    setattr(c, k, v)
    return f


def chain(*fs):
    def f(wb, ws):
        for g in fs:
            g(wb, ws)
    return f


case("format-bold-header", "Header row made bold: one grouped range.", inv(), inv(style_range("A4:D4", font=Font(bold=True))),
     expect=["~ format A4:D4: bold off → on", "formatting: 4 cells"], absent=["cells:"])
case("format-font", "Font family, size and colour.", inv(), inv(style_range("A1:A1", font=Font(name="Arial", size=16, color="C00000"))),
     expect=["~ format A1: font Calibri → Arial; size 11 → 16; color auto → #C00000"])
case("format-italic-underline-strike", "Italic, underline and strikethrough.",
     inv(), inv(style_range("A5:A5", font=Font(italic=True, underline="single", strike=True))),
     expect=["italic off → on", "underline off → on", "strike off → on"])
case("format-fill-added", "A background fill added.", inv(), inv(style_range("A4:D4", fill=PatternFill("solid", fgColor="DDEBF7"))),
     expect=["~ format A4:D4: fill none → #DDEBF7"])
case("format-fill-changed", "A background fill recoloured.",
     inv(style_range("A4:D4", fill=PatternFill("solid", fgColor="DDEBF7"))), inv(style_range("A4:D4", fill=PatternFill("solid", fgColor="FFF2CC"))),
     expect=["~ format A4:D4: fill #DDEBF7 → #FFF2CC"])
case("format-fill-removed", "A background fill removed.", inv(style_range("A4:D4", fill=PatternFill("solid", fgColor="DDEBF7"))), inv(),
     expect=["~ format A4:D4: fill #DDEBF7 → none"])
THIN, THICK = Side(style="thin"), Side(style="medium", color="FF0000")
case("format-borders", "A thin bottom border added and a coloured top border.",
     inv(), inv(style_range("A4:D4", border=Border(bottom=THIN, top=THICK))),
     expect=["border-top none → medium #FF0000", "border-bottom none → thin"])
case("format-number-format", "Number format changed on the price column.", inv(), inv(style_range("C5:C8", number_format="#,##0.00")),
     expect=["~ format C5:C8: format General → #,##0.00"], absent=["cells:"])
case("format-number-becomes-date", "A plain serial number is given a date format: the value is unchanged, its appearance is not.",
     inv(set_("F1", 45306)), inv(chain(set_("F1", 45306), style_range("F1:F1", number_format="yyyy-mm-dd"))),
     expect=["~ format F1: format General → yyyy-mm-dd"], absent=["cells:"])
case("format-alignment", "Centred, top-aligned, wrapped, indented and rotated.",
     inv(), inv(style_range("A4:D4", alignment=Alignment(horizontal="center", vertical="top", wrap_text=True))),
     expect=["align general → center", "valign bottom → top", "wrap off → on"])
case("format-block-grouped", "The same fill applied to a rectangular block is one range, not sixteen lines.",
     inv(), inv(style_range("A5:D8", fill=PatternFill("solid", fgColor="E2EFDA"))), expect=["~ format A5:D8: fill none → #E2EFDA", "formatting: 16 cells"])
case("format-two-groups", "Two different formatting changes stay separate.",
     inv(), inv(chain(style_range("A4:D4", font=Font(bold=True)), style_range("D5:D8", font=Font(italic=True)))),
     expect=["~ format A4:D4: bold off → on", "~ format D5:D8: italic off → on"])
case("format-empty-cells", "Formatting applied to cells that hold no value.", inv(), inv(style_range("F1:G3", fill=PatternFill("solid", fgColor="FFFF00"))),
     expect=["~ format F1:G3: fill none → #FFFF00"], absent=["cells:"])
case("format-unlocked-cells", "Input cells unlocked for a protected template.", inv(), inv(style_range("B5:B8", protection=Protection(locked=False))),
     expect=["~ format B5:B8: locked on → off"])
case("format-ignored-with-no-style", "--no-style hides pure formatting changes.", inv(), inv(style_range("A4:D4", font=Font(bold=True))), args=["--no-style"], **NO_DIFF)
case("format-content-and-style-together", "A cell whose text and formatting both changed is reported in both sections.",
     inv(), inv(chain(set_("A5", "Widget Pro"), style_range("A5:A5", font=Font(bold=True)))), expect=['~ A5: "Widget" → "Widget Pro"', "~ format A5: bold off → on"])
case("format-style-table-reshuffled", "Same visible formatting, but styles were created in a different order (different internal ids): no difference.",
     inv(chain(style_range("A4:D4", font=Font(bold=True)), style_range("D5:D8", fill=PatternFill("solid", fgColor="FFFF00")))),
     inv(chain(style_range("D5:D8", fill=PatternFill("solid", fgColor="FFFF00")), style_range("A4:D4", font=Font(bold=True)))), **NO_DIFF)
case("format-follows-inserted-row", "Formatting on rows below an insertion moves with them: not a change.",
     inv(style_range("C10:D10", font=Font(bold=True))), with_items(MID, tweak=style_range("C11:D11", font=Font(bold=True))),
     expect=["rows inserted: 7"], absent=["format"])


def themed(tint_a, theme_b):
    xfs = '<xf numFmtId="0" fontId="1" fillId="2" borderId="0" xfId="0" applyFill="1"/>'
    st = styles(fonts=f'<font><sz val="11"/><color theme="{theme_b}"/><name val="Calibri"/></font>',
                fills=f'<fill><patternFill patternType="solid"><fgColor theme="4" tint="{tint_a}"/><bgColor indexed="64"/></patternFill></fill>', xfs=xfs)
    return raw([("Sheet", sheet('<row r="1"><c r="A1" s="1" t="inlineStr"><is><t>Header</t></is></c></row>'))], styles_xml=st)


case("format-theme-colours", "Theme colours with tints (as Excel writes them) are resolved to RGB: a lighter tint and a different theme font colour.",
     themed("0.5999938962981048", 1), themed("0.3999755851924192", 9),
     expect=["~ format A1: color auto → #70AD47; fill #B4C7E7 → #8FAADC"])


def rich(runs):
    return raw([("Sheet", sheet('<row r="1"><c r="A1" t="s"><v>0</v></c></row>'))], sst=[runs])


PLAIN_SI = "<t>Total due now</t>"
RICH_SI = '<r><t xml:space="preserve">Total </t></r><r><rPr><b/><sz val="11"/><rFont val="Calibri"/></rPr><t>due now</t></r>'
RICH_SI2 = '<r><t xml:space="preserve">Total </t></r><r><rPr><i/><sz val="11"/><rFont val="Calibri"/></rPr><t>due now</t></r>'
case("format-rich-text-added", "Part of a cell's text made bold (rich text): the text is unchanged, the formatting is not.",
     rich(PLAIN_SI), rich(RICH_SI), expect=["~ format A1: rich-text plain → mixed"], absent=["cells:"])
case("format-rich-text-changed", "Rich-text run formatting changed from bold to italic.", rich(RICH_SI), rich(RICH_SI2), expect=["rich-text mixed → mixed (changed)"])

# ==========================================================================
# layout
# ==========================================================================


def width(col, w):
    return lambda wb, ws: setattr(ws.column_dimensions[col], "width", w)


case("layout-column-width", "A column widened.", inv(width("A", 20)), inv(width("A", 32.5)), expect=["~ column width A: 20 → 32.5", "layout: 1 change"])
case("layout-column-width-set", "A width set where there was none.", inv(), inv(width("B", 18)), expect=["~ column width B: default → 18"])
case("layout-row-height", "A row made taller.", inv(), inv(lambda wb, ws: setattr(ws.row_dimensions[1], "height", 30)), expect=["~ row height 1: default → 30"])
case("layout-hidden-row-and-column", "A row and a column hidden.",
     inv(), inv(lambda wb, ws: (setattr(ws.row_dimensions[6], "hidden", True), setattr(ws.column_dimensions["C"], "hidden", True))),
     expect=["~ column visibility C: visible → hidden", "~ row visibility 6: visible → hidden"])
case("layout-merge-added", "Title merged across the table.", inv(), inv(lambda wb, ws: ws.merge_cells("A1:D1")), expect=["+ merge A1:D1"])
case("layout-merge-removed", "A merge undone.", inv(lambda wb, ws: ws.merge_cells("A1:D1")), inv(), expect=["- merge A1:D1"])
case("layout-merge-resized", "A merge widened.", inv(lambda wb, ws: ws.merge_cells("A1:C1")), inv(lambda wb, ws: ws.merge_cells("A1:D1")),
     expect=["- merge A1:C1", "+ merge A1:D1"])
case("layout-freeze-panes", "Header frozen.", inv(), inv(lambda wb, ws: setattr(ws, "freeze_panes", "A5")), expect=["+ freeze panes: A5"])


def validation(formula):
    def f(wb, ws):
        dv = DataValidation(type="list", formula1=formula)
        ws.add_data_validation(dv)
        dv.add("B5:B8")
    return f


case("layout-validation-added", "A dropdown list added.", inv(), inv(validation('"1,2,3"')), expect=['+ validation B5:B8: list "1,2,3"'])
case("layout-validation-changed", "The dropdown's choices changed.", inv(validation('"1,2,3"')), inv(validation('"1,2,3,4"')),
     expect=['~ validation B5:B8: list "1,2,3" → list "1,2,3,4"'])


def cond(limit, colour):
    return lambda wb, ws: ws.conditional_formatting.add("D5:D8", CellIsRule(operator="greaterThan", formula=[str(limit)], fill=PatternFill("solid", bgColor=colour)))


case("layout-conditional-format-added", "A highlight rule added.", inv(), inv(cond(15, "FFC7CE")),
     expect=["+ conditional format D5:D8: cellIs greaterThan 15 → fill #FFC7CE"])
case("layout-conditional-format-changed", "The rule's threshold and colour changed.", inv(cond(15, "FFC7CE")), inv(cond(20, "C6EFCE")),
     expect=["~ conditional format D5:D8: cellIs greaterThan 15 → fill #FFC7CE → cellIs greaterThan 20 → fill #C6EFCE"])


def link(url):
    return lambda wb, ws: setattr(ws["A1"], "hyperlink", url)


case("layout-hyperlink-added", "A hyperlink added to a cell.", inv(), inv(link("https://example.com/invoices")), expect=["+ hyperlink A1: https://example.com/invoices"])
case("layout-hyperlink-changed", "A hyperlink retargeted.", inv(link("https://example.com/a")), inv(link("https://example.com/b")),
     expect=["~ hyperlink A1: https://example.com/a → https://example.com/b"])


def note(text):
    return lambda wb, ws: setattr(ws["B2"], "comment", Comment(text, "reviewer"))


case("layout-comment-added", "A cell note added.", inv(), inv(note("Pulled from CRM")), expect=['+ comment B2: "Pulled from CRM"'])
case("layout-comment-edited", "A cell note reworded.", inv(note("Pulled from CRM")), inv(note("Pulled from billing")),
     expect=['~ comment B2: "Pulled from CRM" → "Pulled from billing"'])
case("layout-autofilter", "An autofilter turned on.", inv(), inv(lambda wb, ws: setattr(ws.auto_filter, "ref", "A4:D8")), expect=["+ autofilter: A4:D8"])
case("layout-tab-colour", "Sheet tab coloured.", inv(), inv(lambda wb, ws: setattr(ws.sheet_properties, "tabColor", "00B050")), expect=["+ tab color: #00B050"])
case("layout-sheet-protection", "Sheet protected.", inv(), inv(lambda wb, ws: setattr(ws.protection, "sheet", True)), expect=["+ sheet protection: protected"])
case("layout-page-setup", "Page orientation switched to landscape.", inv(), inv(lambda wb, ws: setattr(ws.page_setup, "orientation", "landscape")),
     expect=["page setup", "orientation=landscape"])


def named(name, ref):
    return lambda wb, ws: wb.defined_names.__setitem__(name, DefinedName(name, attr_text=ref))


case("layout-defined-name-added", "A named range added.", inv(), inv(named("TaxRate", "Sheet!$F$1")), expect=["@@ workbook @@", "+ defined name TaxRate: Sheet!$F$1"])
case("layout-defined-name-changed", "A named range repointed.", inv(named("TaxRate", "Sheet!$F$1")), inv(named("TaxRate", "Sheet!$G$1")),
     expect=["~ defined name TaxRate: Sheet!$F$1 → Sheet!$G$1"])
case("layout-print-area", "A print area set.", inv(), inv(lambda wb, ws: setattr(ws, "print_area", "A1:D10")), expect=["Print Area"])
case("layout-ignored-with-no-layout", "--no-layout hides layout changes.", inv(), inv(chain(width("A", 30), lambda wb, ws: ws.merge_cells("A1:D1"))), args=["--no-layout"], **NO_DIFF)
case("layout-ignored-with-content-only", "--content-only hides formatting and layout but keeps content.",
     inv(), inv(chain(width("A", 30), style_range("A4:D4", font=Font(bold=True)), set_("A5", "Widget Pro"))), args=["--content-only"],
     expect=["~ A5:"], absent=["format", "column width"])
case("layout-width-follows-inserted-column", "A custom width on a column that moved right with an inserted column: not a change.",
     inv(width("D", 14)), inv(width("E", 14), sku=True), expect=["columns inserted: B"], absent=["column width"])

# ==========================================================================
# workbook: sheets and embedded objects
# ==========================================================================


def add_sheet(name, rows=6, tweak=None, index=None):
    def f(wb, ws):
        s = wb.create_sheet(name, index)
        for r in range(1, rows + 1):
            s.cell(r, 1, f"line {r}")
            s.cell(r, 2, r * 10)
        if tweak:
            tweak(s)
    return f


case("workbook-sheet-added", "A new sheet: its content is listed.", inv(), inv(add_sheet("Notes", 2)),
     expect=["@@ sheet: Notes (sheet added) @@", '+ row 1: A1 "line 1" | B1 10', "sheet: 1 added"])
case("workbook-sheet-removed", "A sheet deleted.", inv(add_sheet("Notes", 2)), inv(), expect=["@@ sheet: Notes (sheet removed) @@", "- row 1:", "sheet: 1 removed"])
case("workbook-sheet-renamed", "A sheet renamed with its content untouched: detected by content, not listed as removed + added.",
     inv(add_sheet("Lookup")), inv(add_sheet("Reference")), expect=["@@ sheet: Reference (renamed from Lookup) @@", "sheet: 1 renamed"], absent=["sheet added", "sheet removed"])
case("workbook-sheet-renamed-and-edited", "Renamed and one value changed.",
     inv(add_sheet("Lookup")), inv(add_sheet("Reference", tweak=lambda s: s.__setitem__("B3", 35))),
     expect=["(renamed from Lookup)", "~ B3: 30 → 35"])
case("workbook-sheets-reordered", "Sheet order changed.", inv(add_sheet("Notes")), inv(add_sheet("Notes", index=0)),
     expect=["~ sheet order: Sheet, Notes → Notes, Sheet"])
case("workbook-sheet-hidden", "A sheet hidden.", inv(add_sheet("Notes")), inv(add_sheet("Notes", tweak=lambda s: setattr(s, "sheet_state", "hidden"))),
     expect=["@@ sheet: Notes @@", "visibility: visible → hidden"])
case("workbook-sheet-replaced", "A sheet removed and an unrelated one added under another name: not mistaken for a rename.",
     inv(add_sheet("Lookup")), inv(add_sheet("Changelog", tweak=lambda s: [s.cell(r, 1, f"entry {r}") for r in range(1, 7)])),
     expect=["Changelog (sheet added)", "Lookup (sheet removed)"], absent=["renamed"])
case("workbook-sheet-filter", "--sheet restricts the comparison: the change on the other sheet is not reported.",
     inv(add_sheet("Notes")), inv(add_sheet("Notes", tweak=lambda s: s.__setitem__("B3", 99))), args=["--sheet=Sheet"], **NO_DIFF)
case("workbook-sheet-filter-match", "--sheet on the sheet that did change.",
     inv(add_sheet("Notes")), inv(chain(add_sheet("Notes", tweak=lambda s: s.__setitem__("B3", 99)), set_("A5", "x"))), args=["--sheet=Notes"],
     expect=["~ B3: 30 → 99"], absent=["@@ sheet: Sheet @@"])
case("workbook-file-added", "The old side is empty (a newly added file, as git passes /dev/null).", b"", inv(),
     expect=["@@ sheet: Sheet (sheet added) @@", "+ {{ customer.name }}"])
case("workbook-file-deleted", "The new side is empty (a deleted file).", inv(), b"", expect=["@@ sheet: Sheet (sheet removed) @@", "- {{ customer.name }}"])
case("workbook-many-sheets", "Twelve sheets, one cell changed on the ninth.",
     inv(chain(*[add_sheet(f"S{i}") for i in range(12)])), inv(chain(*[add_sheet(f"S{i}", tweak=(lambda s: s.__setitem__("B2", 0)) if i == 8 else None) for i in range(12)])),
     expect=["@@ sheet: S8 @@", "~ B2: 20 → 0", "sheet: 1 modified"])

PNG1 = bytes.fromhex("89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4890000000d49444154789c6360f8cfc000000301010018dd8db00000000049454e44ae426082")
PNG2 = PNG1[:-20] + bytes.fromhex("00") + PNG1[-19:]
CELL = sheet('<row r="1"><c r="A1" t="inlineStr"><is><t>Logo above</t></is></c></row>')
case("workbook-image-added", "An image embedded.", raw([("Sheet", CELL)]), raw([("Sheet", CELL)], parts={"xl/media/image1.png": PNG1}),
     expect=["@@ workbook @@", "+ image 1 image"])
case("workbook-image-replaced", "An image swapped for another.", raw([("Sheet", CELL)], parts={"xl/media/image1.png": PNG1}),
     raw([("Sheet", CELL)], parts={"xl/media/image1.png": PNG2}), expect=["~ image", "content changed"])
case("workbook-image-renumbered", "The same image stored under a different part name (tools renumber freely): no difference.",
     raw([("Sheet", CELL)], parts={"xl/media/image1.png": PNG1}), raw([("Sheet", CELL)], parts={"xl/media/image7.png": PNG1}), **NO_DIFF)

# ==========================================================================
# reader: different XML encodings of the same visible workbook must be equal
# ==========================================================================

SHARED = raw([("Sheet", sheet('<row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row><row r="2"><c r="A2" t="s"><v>1</v></c><c r="B2"><v>3.5</v></c></row>'))],
             sst=["<t>Name</t>", "<t>{{ value }}</t>"])
INLINE = raw([("Sheet", sheet('<row r="1"><c r="A1" t="inlineStr"><is><t>Name</t></is></c><c r="B1" t="inlineStr"><is><t>{{ value }}</t></is></c></row>'
                              '<row r="2"><c r="A2" t="inlineStr"><is><t>{{ value }}</t></is></c><c r="B2"><v>3.5</v></c></row>'))])
case("reader-inline-vs-shared-strings", "Shared strings versus inline strings.", SHARED, INLINE, **NO_DIFF)
case("reader-shared-string-order", "The shared-string table in a different order.", SHARED,
     raw([("Sheet", sheet('<row r="1"><c r="A1" t="s"><v>1</v></c><c r="B1" t="s"><v>0</v></c></row><row r="2"><c r="A2" t="s"><v>0</v></c><c r="B2"><v>3.5</v></c></row>'))],
         sst=["<t>{{ value }}</t>", "<t>Name</t>"]), **NO_DIFF)
PREFIXED = raw([("Sheet", sheet('<x:row r="1"><x:c r="A1" t="inlineStr"><x:is><x:t>Name</x:t></x:is></x:c><x:c r="B1" t="inlineStr"><x:is><x:t>{{ value }}</x:t></x:is></x:c></x:row>'
                                '<x:row r="2"><x:c r="A2" t="inlineStr"><x:is><x:t>{{ value }}</x:t></x:is></x:c><x:c r="B2"><x:v>3.5</x:v></x:c></x:row>', prefix="x"))])
case("reader-namespace-prefixes", "Every element carries a namespace prefix (as some .NET writers do).", SHARED, PREFIXED, **NO_DIFF)
NO_REFS = raw([("Sheet", sheet('<row><c t="inlineStr"><is><t>Name</t></is></c><c t="inlineStr"><is><t>{{ value }}</t></is></c></row>'
                               '<row><c t="inlineStr"><is><t>{{ value }}</t></is></c><c><v>3.5</v></c></row>'))])
case("reader-cells-without-addresses", "Rows and cells without r= attributes (positions are implied).", SHARED, NO_REFS, **NO_DIFF)
case("reader-absolute-part-paths", "Relationship targets written as absolute paths, workbook at an unusual location.", SHARED,
     raw([("Sheet", sheet('<row r="1"><c r="A1" t="inlineStr"><is><t>Name</t></is></c><c r="B1" t="inlineStr"><is><t>{{ value }}</t></is></c></row>'
                          '<row r="2"><c r="A2" t="inlineStr"><is><t>{{ value }}</t></is></c><c r="B2"><v>3.5</v></c></row>'))], absolute_targets=True, workbook_path="xl/wb/book.xml"), **NO_DIFF)
EXPLICIT_F = sheet("".join(f'<row r="{r}"><c r="A{r}"><v>{r}</v></c><c r="B{r}"><f>A{r}*$A$1+SUM(A$1:A{r})</f></c></row>' for r in range(1, 6)))
SHARED_F = sheet('<row r="1"><c r="A1"><v>1</v></c><c r="B1"><f t="shared" ref="B1:B5" si="0">A1*$A$1+SUM(A$1:A1)</f><v>2</v></c></row>'
                 + "".join(f'<row r="{r}"><c r="A{r}"><v>{r}</v></c><c r="B{r}"><f t="shared" si="0"/><v>0</v></c></row>' for r in range(2, 6)))
case("reader-shared-formulas", "Excel's shared formulas (one master, the rest implied) expand to the same explicit formulas.",
     raw([("Sheet", EXPLICIT_F)]), raw([("Sheet", SHARED_F)]), **NO_DIFF)
case("reader-shared-formula-master-edited", "Editing the master of a shared formula changes every cell that shares it.",
     raw([("Sheet", SHARED_F)]), raw([("Sheet", SHARED_F.replace("A1*$A$1+SUM", "A1*$A$2+SUM"))]),
     expect=["~ B1: =A1*$A$1+SUM(A$1:A1) → =A1*$A$2+SUM(A$1:A1)", "~ B5: =A5*$A$1+SUM(A$1:A5) → =A5*$A$2+SUM(A$1:A5)", "cells: 5 changed"])
DATE_XF = styles(xfs='<xf numFmtId="14" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/>')
DATE_CELL = sheet('<row r="1"><c r="A1" s="1"><v>44000</v></c></row>')
case("reader-date-systems", "The same serial number under the 1900 and 1904 date systems is a different date.",
     raw([("Sheet", DATE_CELL)], styles_xml=DATE_XF), raw([("Sheet", DATE_CELL)], styles_xml=DATE_XF, workbook_pr='<workbookPr date1904="1"/>'),
     expect=["~ date system: 1900 → 1904", "every date in the workbook shifts"])
case("reader-escaped-control-characters", "_x000D_ style escapes decode to the same text as a literal character.",
     raw([("Sheet", sheet('<row r="1"><c r="A1" t="inlineStr"><is><t>a_x0009_b</t></is></c></row>'))]),
     raw([("Sheet", sheet('<row r="1"><c r="A1" t="inlineStr"><is><t>a&#9;b</t></is></c></row>'))]), **NO_DIFF)
case("reader-phonetic-runs-ignored", "Phonetic guide text (Japanese furigana) is not part of the cell's value.",
     raw([("Sheet", sheet('<row r="1"><c r="A1" t="s"><v>0</v></c></row>'))], sst=["<t>東京</t>"]),
     raw([("Sheet", sheet('<row r="1"><c r="A1" t="s"><v>0</v></c></row>'))], sst=['<t>東京</t><rPh sb="0" eb="2"><t>トウキョウ</t></rPh><phoneticPr fontId="1"/>']), **NO_DIFF)
case("reader-unsorted-cells", "Rows written out of order are still compared by address.",
     raw([("Sheet", sheet('<row r="1"><c r="A1"><v>1</v></c><c r="B1"><v>2</v></c></row><row r="2"><c r="A2"><v>3</v></c></row>'))]),
     raw([("Sheet", sheet('<row r="2"><c r="A2"><v>3</v></c></row><row r="1"><c r="B1"><v>2</v></c><c r="A1"><v>1</v></c></row>'))]), **NO_DIFF)
case("reader-xml-entities", "Entities and CDATA in text and formulas.",
     raw([("Sheet", sheet('<row r="1"><c r="A1" t="inlineStr"><is><t>R&amp;D &lt;draft&gt;</t></is></c><c r="B1"><f>IF(A1&lt;&gt;"",1,0)</f></c></row>'))]),
     raw([("Sheet", sheet('<row r="1"><c r="A1" t="inlineStr"><is><t><![CDATA[R&D <draft>]]></t></is></c><c r="B1"><f>IF(A1&lt;&gt;"",1,0)</f></c></row>'))]), **NO_DIFF)
case("reader-default-column-widths", "Auto-computed (non-custom) column widths rewritten by a tool are not a change.",
     raw([("Sheet", sheet('<row r="1"><c r="A1"><v>1</v></c></row>', before='<cols><col min="1" max="1" width="9.140625"/></cols>'))]),
     raw([("Sheet", sheet('<row r="1"><c r="A1"><v>1</v></c></row>', before='<cols><col min="1" max="16384" width="8.7109375"/></cols>'))]), **NO_DIFF)
case("reader-full-width-custom-columns", "A custom width applied to all 16384 columns collapses to one line.",
     raw([("Sheet", sheet('<row r="1"><c r="A1"><v>1</v></c></row>'))]),
     raw([("Sheet", sheet('<row r="1"><c r="A1"><v>1</v></c></row>', before='<cols><col min="1" max="16384" width="20" customWidth="1"/></cols>'))]),
     expect=["~ column width A:XFD: default → 20", "layout: 1 change"])

# ==========================================================================
# scenarios: realistic multi-change revisions
# ==========================================================================


def styled_invoice(wb, ws):
    invoice(ws)
    ws["A1"].font = Font(bold=True, size=16)
    ws.merge_cells("A1:D1")
    for c in ws["A4:D4"][0]:
        c.font, c.fill, c.border = Font(bold=True), PatternFill("solid", fgColor="DDEBF7"), Border(bottom=Side(style="thin"))
    for r in range(5, 11):
        ws.cell(r, 4).number_format = "#,##0.00"
    ws["D10"].font = Font(bold=True)
    ws.column_dimensions["A"].width = 32
    ws.freeze_panes = "A5"
    look = wb.create_sheet("Lookup")
    for i in range(1, 6):
        look.cell(i, 1, f"code-{i}")
        look.cell(i, 2, i * 10)


def styled_invoice_v2(wb, ws):
    invoice(ws, items=MID, customer="{{ customer.display_name }}")
    ws["A1"].font = Font(bold=True, size=18)
    ws.merge_cells("A1:D1")
    for c in ws["A4:D4"][0]:
        c.font, c.fill, c.border = Font(bold=True), PatternFill("solid", fgColor="FFF2CC"), Border(bottom=Side(style="thin"))
    for r in range(5, 12):
        ws.cell(r, 4).number_format = "#,##0.00"
    ws["D11"].font = Font(bold=True)
    ws["A13"] = "Thank you, {{ customer.display_name }}!"
    ws.column_dimensions["A"].width = 40
    ws.freeze_panes = "A5"
    look = wb.create_sheet("Lookup")
    for i in range(1, 6):
        look.cell(i, 1, f"code-{i}")
        look.cell(i, 2, 35 if i == 3 else i * 10)
    wb.create_sheet("Changelog")["A1"] = "v2: sprocket line, new header colour"


case("scenario-invoice-revision", "A typical template revision: renamed placeholder, a new line item, restyled header, wider column, a lookup value and a new sheet.",
     book(styled_invoice), book(styled_invoice_v2),
     expect=["- {{ customer.name }}", "+ {{ customer.display_name }}  (Sheet!B2, Sheet!A13)", "rows inserted: 7", "~ format A4:D4: fill #DDEBF7 → #FFF2CC",
             "~ format A1: size 16 → 18", "~ column width A: 32 → 40", "~ B3: 30 → 35", "Changelog (sheet added)"],
     absent=["\n! ", "not adjusted", "did not move"])


def scripted_edit(wb, ws):
    styled_invoice(wb, ws)
    ws.insert_rows(3)  # a script adds a PO line and forgets everything below it
    ws["A3"], ws["B3"] = "PO number", "{{ invoice.po_number }"


case("scenario-careless-script", "A script inserts a row with openpyxl: a brace typo, stale formulas, and a merge/freeze that stayed put are all surfaced.",
     book(styled_invoice), book(scripted_edit),
     expect=["! Sheet!B3: opening {{ without closing }}", "rows inserted: 3", "references were not adjusted"])


def report(months, note_text, fmt):
    def f(wb, ws):
        ws.title = "Report"
        ws["A1"] = "{{ report.title }}"
        ws["A2"] = note_text
        heads = ["Region"] + months + ["Total"]
        L = openpyxl.utils.get_column_letter
        for i, h in enumerate(heads):
            ws.cell(4, i + 1, h).font = Font(bold=True)
        ws["A5"] = "{% for row in regions %}"
        ws["A6"] = "{{ row.region }}"
        for i, m in enumerate(months):
            c = ws.cell(6, i + 2, "{{ row.%s }}" % m.lower())
            c.number_format = fmt
        ws.cell(6, len(months) + 2, f"=SUM(B6:{L(len(months) + 1)}6)").number_format = fmt
        ws["A7"] = "{% endfor %}"
    return f


case("scenario-report-gains-a-month", "A monthly report template gains a column, a new number format and a reworded note.",
     book(report(["Jan", "Feb", "Mar"], "Figures in EUR", "#,##0")), book(report(["Jan", "Feb", "Mar", "Apr"], "Figures in kEUR", "#,##0.0")),
     expect=["columns inserted: E", "+ {{ row.apr }}  (Report!E6)", '~ A2: "Figures in EUR" → "Figures in kEUR"', "format #,##0 → #,##0.0"],
     absent=["\n! ", "- {{"])


# ==========================================================================
# regressions: cases found by adversarial testing
# ==========================================================================


def grid(rows, title="Sheet"):
    def build(wb, ws):
        ws.title = title
        for r, row in enumerate(rows, 1):
            for c, v in enumerate(row, 1):
                if v is not None:
                    ws.cell(r, c, v)
    return book(build)


NUMS = [[i, i * 2] for i in range(1, 6)]
case("regress-row-above-unlabelled-totals", "A row added directly above a totals row that has no text label (only formulas). The new row is the insertion; the hand-extended SUMs are real edits.",
     grid(NUMS + [["=SUM(A1:A5)", "=SUM(B1:B5)"]]), grid(NUMS + [[77, 88], ["=SUM(A1:A6)", "=SUM(B1:B6)"]]),
     expect=["rows inserted: 6", "+ row 6: A6 77 | B6 88", "~ A7 (was A6): =SUM(A1:A5) → =SUM(A1:A6)"], absent=["→ 77", "\n- "])
case("regress-column-next-to-formula-column", "A column inserted directly left of a formula column that has no header.",
     grid([[i, i * 1.5, f"=A{i}*B{i}"] for i in range(1, 7)]), grid([[i, i * 1.5, f"n{i}", f"=A{i}*B{i}"] for i in range(1, 7)]),
     expect=["columns inserted: C", '+ column C: C1 "n1"'], absent=["\n~ ", "\n- "])
BIG = [[f"item{i}", f"desc{i}", i, "EUR"] for i in range(600)]
case("regress-every-row-edited-plus-insert", "600 rows, every one edited in column C, and a new row at the very top: still one insertion, not a cascade.",
     grid(BIG), grid([["NEW", "row", 0, "EUR"]] + [[r[0], r[1], r[2] + 1, r[3]] for r in BIG]),
     expect=["rows inserted: 1\n", "cells: 600 changed, 4 added", "~ C2 (was C1): 0 → 1"], absent=["item0\" →"])


def two_sheets(main, other_rows):
    def build(wb, ws):
        ws.title = "Main"
        for k, v in main.items():
            ws[k] = v
        o = wb.create_sheet("Other")
        for r, row in enumerate(other_rows, 1):
            for c, v in enumerate(row, 1):
                o.cell(r, c, v)
    return book(build)


OTHER = [[f"r{i}", i] for i in range(1, 8)]
OTHER_INS = OTHER[:3] + [["NEW", 99]] + OTHER[3:]
OTHER_DEL = OTHER[:3] + OTHER[4:]
case("regress-cross-sheet-range", "A formula summing a range on another sheet, where a row was inserted inside that range.",
     two_sheets({"A1": "=SUM(Other!B1:B7)", "A2": "=Other!B5", "A3": "=SUM('Other'!$B$1:$B$7)"}, OTHER),
     two_sheets({"A1": "=SUM(Other!B1:B8)", "A2": "=Other!B6", "A3": "=SUM('Other'!$B$1:$B$8)"}, OTHER_INS),
     expect=["@@ sheet: Other @@", "rows inserted: 4"], absent=["@@ sheet: Main @@", "\n~ "])
case("regress-cross-sheet-range-own-sheet-shift", "The formula's own sheet shifts but the other sheet does not: the range on the other sheet must stay as written.",
     book(lambda wb, ws: (invoice(ws), ws.__setitem__("F10", "=SUM(Other!A1:A7)"), wb.create_sheet("Other").__setitem__("A1", 1))),
     book(lambda wb, ws: (invoice(ws, items=MID), ws.__setitem__("F11", "=SUM(Other!A1:A7)"), wb.create_sheet("Other").__setitem__("A1", 1))),
     expect=["rows inserted: 7"], absent=["\n~ ", "not adjusted"])
case("regress-range-shrinks-on-delete", "Deleting a row at the edge of a summed range shrinks the range (as Excel does): not a formula change.",
     two_sheets({"A1": "=SUM(Other!B1:B4)", "A2": "=SUM(Other!B4:B7)", "A3": "=SUM(Other!B2:B6)"}, OTHER),
     two_sheets({"A1": "=SUM(Other!B1:B3)", "A2": "=SUM(Other!B4:B6)", "A3": "=SUM(Other!B2:B5)"}, OTHER_DEL),
     expect=["rows deleted: 4"], absent=["@@ sheet: Main @@", "\n~ "])

WHOLE_EXPLICIT = sheet('<row r="5"><c r="A5"><f>SUM(A:A)+SUM(1:1)</f></c><c r="B5"><f>SUM(B:B)+SUM(1:1)</f></c><c r="C5"><f>SUM(C:C)+SUM(1:1)</f></c></row>'
                       '<row r="6"><c r="A6"><f>SUM(A:A)+SUM(2:2)</f></c></row>')
WHOLE_SHARED = sheet('<row r="5"><c r="A5"><f t="shared" ref="A5:C5" si="0">SUM(A:A)+SUM(1:1)</f></c><c r="B5"><f t="shared" si="0"/></c><c r="C5"><f t="shared" si="0"/></c></row>'
                     '<row r="6"><c r="A6"><f>SUM(A:A)+SUM(2:2)</f></c></row>')
case("regress-shared-formula-whole-column", "Shared formulas with whole-column (A:A) references, as Excel writes after a fill-right.",
     raw([("Sheet", WHOLE_EXPLICIT)]), raw([("Sheet", WHOLE_SHARED)]), **NO_DIFF)


def ruled(top_items, start):
    """Validation, conditional format (with a relative formula), a named range and a print area that all sit on the item rows."""
    def tweak(wb, ws):
        end = start + len(top_items) - 1
        dv = DataValidation(type="list", formula1=f"=$A${start}:$A${end}")
        ws.add_data_validation(dv)
        dv.add(f"F{start}")
        from openpyxl.formatting.rule import FormulaRule
        ws.conditional_formatting.add(f"B{start}:B{end}", FormulaRule(formula=[f"$C{start}>3"], fill=PatternFill("solid", bgColor="00FF00")))
        wb.defined_names["Items"] = DefinedName("Items", attr_text=f"Sheet!$A${start}:$A${end}")
        ws.print_area = f"A1:D{end + 2}"
    return tweak


case("regress-rules-and-names-follow-insert", "Validation lists, conditional-format formulas, named ranges and the print area that grew with an inserted row are not changes.",
     inv(ruled(ITEMS, 5)), with_items(MID, tweak=ruled(MID, 5)), expect=["rows inserted: 7"], absent=["validation", "conditional format", "defined name", "\n~ "])
case("regress-named-range-left-behind", "A row was inserted at the top but the named range still points at the old rows.",
     inv(named("Items", "Sheet!$A$5:$A$8")), inv(named("Items", "Sheet!$A$5:$A$8"), top=1),
     expect=["rows inserted: 1", "defined name Items"])


def rich_inline(bold):
    def f(wb, ws):
        from openpyxl.cell.rich_text import CellRichText, TextBlock
        from openpyxl.cell.text import InlineFont
        ws["F1"] = CellRichText("plain ", TextBlock(InlineFont(b=True) if bold else InlineFont(i=True), "emphasis"))
    return f


case("regress-rich-text-inline-strings", "Rich-text run formatting changed (bold → italic) in the inline-string form openpyxl writes.",
     inv(rich_inline(True)), inv(rich_inline(False)), expect=["~ format F1: rich-text mixed → mixed (changed)"], absent=["cells:"])


def colour_scale(start):
    from openpyxl.formatting.rule import ColorScaleRule
    return lambda wb, ws: ws.conditional_formatting.add("D5:D8", ColorScaleRule(start_type="min", start_color=start, end_type="max", end_color="00FF00"))


case("regress-colour-scale-changed", "A colour scale's start colour changed.", inv(colour_scale("FF0000")), inv(colour_scale("0000FF")),
     expect=["~ conditional format D5:D8: colorScale", "#FF0000", "#0000FF"])
case("regress-formula-with-newline", "A formula wrapped with Alt+Enter stays on one output line.",
     inv(set_("F1", "=1")), inv(set_("F1", '=IF(B5>1,\n"many",\n"one")')), expect=['~ F1: =1 → =IF(B5>1,\\n"many",\\n"one")'])
case("regress-warning-for-repeated-typo", "The same brace typo already exists in another cell; the new occurrence must still be flagged.",
     inv(set_("F1", "{{ a }")), inv(chain(set_("F1", "{{ a }"), set_("F2", "{{ a }"))), expect=["! Sheet!F2: opening {{ without closing }}"], absent=["! Sheet!F1"])
case("regress-whitespace-control-tags", "Jinja whitespace control ({%- -%}, {{- -}}) does not change which tag it is.",
     inv(chain(set_("F1", "{% endfor %}"), set_("F2", "{{ total }}"))), inv(chain(set_("F1", "{%- endfor -%}"), set_("F2", "{{- total -}}"))),
     expect=["~ F1:", "~ F2:"], absent=["@@ placeholders @@", "\n! "])
case("regress-triple-braces", "Three braces are flagged.", inv(), inv(set_("F1", "{{{ total }}}")), expect=["! Sheet!F1: three braces where two are expected"])
case("regress-placeholder-twice-in-one-cell", "A tag used twice in one cell is listed once.", inv(), inv(set_("F1", "{{ a }} and {{ a }}")),
     expect=["+ {{ a }}  (Sheet!F1)\n"])
case("regress-sheet-filter-follows-rename", "--sheet with the new name of a renamed sheet compares it with its old self.",
     inv(add_sheet("Lookup")), inv(add_sheet("Reference", tweak=lambda s: s.__setitem__("B3", 35))), args=["--sheet=Reference"],
     expect=["(renamed from Lookup)", "~ B3: 30 → 35"], absent=["sheet added"])
case("regress-empty-sheets-are-not-renames", "An empty sheet removed and a different empty sheet added: not a rename.",
     inv(lambda wb, ws: wb.create_sheet("Scratch")), inv(lambda wb, ws: wb.create_sheet("Todo")), expect=["Todo (sheet added)", "Scratch (sheet removed)"], absent=["renamed"])
case("regress-blank-row-filled", "A cell typed into a previously blank row between content is a cell, not a deleted and an inserted row.",
     inv(), inv(set_("A3", "Reference")), expect=['+ A3: "Reference"'], absent=["rows inserted", "rows deleted"])
DUR = styles(xfs='<xf numFmtId="46" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/>')
case("regress-duration-is-not-a-date", "A 30-hour duration ([h]:mm:ss) is not rendered as a calendar date.",
     raw([("Sheet", sheet('<row r="1"><c r="A1" s="1"><v>1.25</v></c></row>'))], styles_xml=DUR),
     raw([("Sheet", sheet('<row r="1"><c r="A1" s="1"><v>1.5</v></c></row>'))], styles_xml=DUR), expect=["~ A1: 1.25 → 1.5"], absent=["1900"])
case("regress-array-formula", "A normal formula turned into an array formula (Ctrl+Shift+Enter) evaluates differently.",
     raw([("Sheet", sheet('<row r="1"><c r="A1"><v>1</v></c><c r="B1"><f>SUM(A1:A2*2)</f></c></row>'))]),
     raw([("Sheet", sheet('<row r="1"><c r="A1"><v>1</v></c><c r="B1"><f t="array" ref="B1">SUM(A1:A2*2)</f></c></row>'))]),
     expect=["B1"], known_bug="array formulas are read as ordinary formulas")


def header_footer(text):
    return lambda wb, ws: setattr(ws.oddHeader.center, "text", text)


case("regress-header-footer", "Print header text changed.", inv(header_footer("Draft")), inv(header_footer("Final")),
     expect=["Final"], known_bug="print headers/footers and margins are not read")
case("regress-sheet-rename-follows-in-formulas", "A sheet was renamed and formulas pointing at it were updated to the new name.",
     book(lambda wb, ws: (invoice(ws), add_sheet("Lookup")(wb, ws), ws.__setitem__("F1", "=Lookup!B3"))),
     book(lambda wb, ws: (invoice(ws), add_sheet("Rates")(wb, ws), ws.__setitem__("F1", "=Rates!B3"))),
     expect=["(renamed from Lookup)"], absent=["\n~ F1"], known_bug="formulas that follow a sheet rename are reported as changed")

# ==========================================================================
# invalid inputs (single files; each must fail cleanly with a useful message)
# ==========================================================================

GOOD = inv()
INVALID_FILES = {
    "not-a-zip.xlsx": (b"This is not a spreadsheet.\n", "not a valid xlsx"),
    "truncated.xlsx": (GOOD[: len(GOOD) // 2], "not a valid xlsx"),
    "zip-without-workbook.xlsx": (None, "missing workbook part"),
    "legacy-xls-header.xlsx": (bytes.fromhex("d0cf11e0a1b11ae1") + b"\0" * 504, "not a valid xlsx"),
    "html-export.xlsx": (b"<html><body><table><tr><td>fake</td></tr></table></body></html>", "not a valid xlsx"),
}
_buf = io.BytesIO()
with zipfile.ZipFile(_buf, "w") as _z:
    _z.writestr(zipfile.ZipInfo("hello.txt", date_time=STAMP), "just a zip")
INVALID_FILES["zip-without-workbook.xlsx"] = (_buf.getvalue(), "missing workbook part")
INVALID_FILES["truncated-sheet-xml.xlsx"] = (raw([("Sheet", '<worksheet><sheetData><row r="1"><c r="A1"><v>1</v>')]), "truncated or malformed")
INVALID_FILES["sheet-part-missing.xlsx"] = (
    (lambda z: z)(raw([("Sheet", sheet(""))], parts={})).replace(b"xl/worksheets/sheet1.xml", b"xl/worksheets/sheetX.xml"), "missing sheet part")


def main():
    only = sys.argv[1] if len(sys.argv) > 1 else ""
    names = [c["name"] for c in REGISTRY]
    assert len(names) == len(set(names)), "duplicate case names"
    os.makedirs(CASES, exist_ok=True)
    if not only:
        for stale in sorted(set(os.listdir(CASES)) - set(names)):
            shutil.rmtree(os.path.join(CASES, stale))
            print("removed stale case", stale)
    for c in REGISTRY:
        if only not in c["name"]:
            continue
        d = os.path.join(CASES, c["name"])
        os.makedirs(d, exist_ok=True)
        for side in ("old", "new"):
            with open(os.path.join(d, side + ".xlsx"), "wb") as f:
                f.write(c[side])
        meta = {k: c[k] for k in ("description", "args", "expect", "absent")}
        if c["known_bug"]:
            meta["known_bug"] = c["known_bug"]
        with open(os.path.join(d, "case.json"), "w", encoding="utf-8") as f:
            json.dump(meta, f, indent=2, ensure_ascii=False)
            f.write("\n")
    os.makedirs(INVALID, exist_ok=True)
    manifest = {}
    for name, (data, message) in INVALID_FILES.items():
        with open(os.path.join(INVALID, name), "wb") as f:
            f.write(data)
        manifest[name] = message
    with open(os.path.join(INVALID, "expected-errors.json"), "w") as f:
        json.dump(manifest, f, indent=2)
        f.write("\n")
    print(f"{len(REGISTRY)} cases, {len(INVALID_FILES)} invalid files")


if __name__ == "__main__":
    main()
