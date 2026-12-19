#!/usr/bin/env python3
"""The .docx half of the xdiffy test corpus.

    python tests/corpus/docx_cases.py            # (re)write every docx case
    python tests/corpus/docx_cases.py table      # only cases whose name contains "table"

`generate.py` imports this module and writes these cases together with the
workbook ones; run on its own, this script needs nothing but the standard
library. Output is byte-stable.

Three kinds of fixtures:
  * documents built here from literal WordprocessingML, shaped the way Word
    writes them (styles part, theme, numbering, settings, relationships)
  * the same, deliberately saved "differently" (other prefixes, split runs,
    renumbered ids...) for the reader- cases, which must show no differences
  * files saved by real Word and LibreOffice, kept in real/ (see real/README.md)
"""
import io, json, os, re, shutil, struct, sys, zipfile, zlib

HERE = os.path.dirname(os.path.abspath(__file__))
CASES = os.path.join(HERE, "cases")
INVALID = os.path.join(HERE, "invalid")
REAL = os.path.join(HERE, "real")
STAMP = (2020, 1, 1, 0, 0, 0)

REGISTRY = []


def case(name, description, old, new, expect=(), absent=(), args=(), known_bug=None):
    """Same contract as generate.case; every name gets the docx- prefix."""
    REGISTRY.append(dict(name="docx-" + name, description=description, old=old, new=new, expect=list(expect), absent=list(absent),
                         args=list(args), known_bug=known_bug, ext="docx"))


NO_DIFF = dict(expect=["no differences"], absent=["@@"])

# --------------------------------------------------------------------------
# WordprocessingML builder

W = "http://schemas.openxmlformats.org/wordprocessingml/2006/main"
R_NS = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
NS = (
    f'xmlns:w="{W}" xmlns:r="{R_NS}" '
    'xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" '
    'xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" '
    'xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture" '
    'xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" '
    'xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape" '
    'xmlns:v="urn:schemas-microsoft-com:vml" xmlns:o="urn:schemas-microsoft-com:office:office" '
    'xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"'
)
XML = '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n'
REL = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
PKG_REL = "http://schemas.openxmlformats.org/package/2006/relationships"
CT = "application/vnd.openxmlformats-officedocument.wordprocessingml"


def esc(s):
    return s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


def text_xml(text, tag="w:t"):
    """Text as run content: tabs and line breaks become their elements."""
    out = []
    for piece in re.split(r"(\t|\n)", text):
        if piece == "\t":
            out.append("<w:tab/>")
        elif piece == "\n":
            out.append("<w:br/>")
        elif piece:
            out.append(f'<{tag} xml:space="preserve">{esc(piece)}</{tag}>')
    return "".join(out)


def rpr(b=None, i=None, u=None, strike=None, color=None, size=None, font=None, hl=None, rstyle=None, vert=None, caps=None,
        smallcaps=None, shade=None, hidden=None, extra=""):
    flag = lambda tag, v: "" if v is None else (f"<w:{tag}/>" if v is True else f'<w:{tag} w:val="{"1" if v else "0"}"/>')
    x = ""
    if rstyle:
        x += f'<w:rStyle w:val="{rstyle}"/>'
    if font:
        x += f'<w:rFonts w:ascii="{font}" w:hAnsi="{font}"/>'
    x += flag("b", b) + flag("i", i) + flag("caps", caps) + flag("smallCaps", smallcaps) + flag("strike", strike) + flag("vanish", hidden)
    if color:
        x += f'<w:color w:val="{color}"/>'
    if size:
        x += f'<w:sz w:val="{int(size * 2)}"/><w:szCs w:val="{int(size * 2)}"/>'
    if hl:
        x += f'<w:highlight w:val="{hl}"/>'
    if u:
        x += f'<w:u w:val="{"single" if u is True else u}"/>'
    if shade:
        x += f'<w:shd w:val="clear" w:color="auto" w:fill="{shade}"/>'
    if vert:
        x += f'<w:vertAlign w:val="{vert}"/>'
    x += extra
    return f"<w:rPr>{x}</w:rPr>" if x else ""


def R(text="", raw="", **fmt):
    """A run. `raw` is extra run content (a drawing, a field character...)."""
    return f"<w:r>{rpr(**fmt)}{text_xml(text)}{raw}</w:r>"


def runs(parts):
    return "".join(p if p.startswith("<") else R(p) for p in parts)


def ppr(style=None, align=None, num=None, ind=None, space=None, line=None, keep=None, pbb=None, extra=""):
    x = ""
    if style:
        x += f'<w:pStyle w:val="{style}"/>'
    if keep:
        x += "<w:keepNext/>"
    if pbb:
        x += "<w:pageBreakBefore/>"
    if num:
        x += f'<w:numPr><w:ilvl w:val="{num[1]}"/><w:numId w:val="{num[0]}"/></w:numPr>'
    if space or line:
        before, after = space or (None, None)
        x += "<w:spacing" + (f' w:before="{before}"' if before is not None else "") + (f' w:after="{after}"' if after is not None else "")
        x += (f' w:line="{line}" w:lineRule="auto"' if line else "") + "/>"
    if ind:
        left, first = ind
        x += f'<w:ind w:left="{left}"' + (f' w:hanging="{-first}"' if first < 0 else (f' w:firstLine="{first}"' if first else "")) + "/>"
    if align:
        x += f'<w:jc w:val="{align}"/>'
    x += extra
    return f"<w:pPr>{x}</w:pPr>" if x else ""


def P(*parts, **props):
    """A paragraph. Plain strings become unformatted runs; anything starting with `<` is taken as XML."""
    return f"<w:p>{ppr(**props)}{runs(parts)}</w:p>"


def H(text, level=1, **props):
    return P(text, style=f"Heading{level}", **props)


def BULLET(*parts, level=0, num=1, **props):
    return P(*parts, style="ListParagraph", num=(num, level), **props)


def NUMBERED(*parts, level=0, **props):
    return BULLET(*parts, level=level, num=2, **props)


def LINK(rid, *parts):
    return f'<w:hyperlink r:id="{rid}" w:history="1">{runs([p if p.startswith("<") else R(p, rstyle="Hyperlink") for p in parts])}</w:hyperlink>'


def FIELD(instr, result, **fmt):
    """A complex field, the way Word writes one: begin, instruction, separate, result, end."""
    char = lambda t: R(raw=f'<w:fldChar w:fldCharType="{t}"/>')
    return char("begin") + R(raw=f'<w:instrText xml:space="preserve"> {esc(instr)} </w:instrText>') + char("separate") + R(result, **fmt) + char("end")


def SIMPLE_FIELD(instr, result):
    return f'<w:fldSimple w:instr=" {esc(instr)} ">{R(result)}</w:fldSimple>'


def FN(note_id, kind="footnote"):
    return R(raw=f'<w:{kind}Reference w:id="{note_id}"/>', rstyle="FootnoteReference")


def CMT(comment_id, *parts):
    """Text a comment is attached to, with the comment's reference mark."""
    return (f'<w:commentRangeStart w:id="{comment_id}"/>{runs(parts)}<w:commentRangeEnd w:id="{comment_id}"/>'
            + R(raw=f'<w:commentReference w:id="{comment_id}"/>', rstyle="CommentReference"))


def INS(*parts, rev=1, author="Dana Reviewer"):
    return f'<w:ins w:id="{rev}" w:author="{author}" w:date="2020-01-01T00:00:00Z">{runs(parts)}</w:ins>'


def DEL(text, rev=2, author="Dana Reviewer", **fmt):
    return f'<w:del w:id="{rev}" w:author="{author}" w:date="2020-01-01T00:00:00Z"><w:r>{rpr(**fmt)}{text_xml(text, "w:delText")}</w:r></w:del>'


def TC(*content, span=None, vmerge=None, width=2000):
    """A table cell. Strings become paragraphs."""
    pr = f'<w:tcW w:w="{width}" w:type="dxa"/>' + (f'<w:gridSpan w:val="{span}"/>' if span else "")
    if vmerge:
        pr += "<w:vMerge/>" if vmerge == "continue" else '<w:vMerge w:val="restart"/>'
    body = "".join(c if c.startswith("<") else P(c) for c in content) or "<w:p/>"
    return f"<w:tc><w:tcPr>{pr}</w:tcPr>{body}</w:tc>"


def TR(*cells, pr=""):
    return f"<w:tr>{('<w:trPr>' + pr + '</w:trPr>') if pr else ''}{''.join(c if c.startswith('<w:tc>') else TC(c) for c in cells)}</w:tr>"


def TBL(*rows, cols=None):
    """A table. Rows are lists of cells (strings or TC(...)), or ready TR(...) XML."""
    rows = [r if isinstance(r, str) else TR(*r) for r in rows]
    n = cols or max(r.count("<w:tc>") for r in rows)
    grid = "".join('<w:gridCol w:w="2000"/>' for _ in range(n))
    return (f'<w:tbl><w:tblPr><w:tblStyle w:val="TableGrid"/><w:tblW w:w="0" w:type="auto"/></w:tblPr>'
            f"<w:tblGrid>{grid}</w:tblGrid>{''.join(rows)}</w:tbl>")


def png(rgb, w=8, h=8):
    """A solid-colour PNG, small and deterministic."""
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    raw = b"".join(b"\x00" + bytes(rgb) * w for _ in range(h))
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")


CM = 360000


def IMG(rid, alt="", cm=(4, 3), floating=None, pic_id=1):
    """A picture in a run. `floating` is (wrap element name, x cm, y cm) for an anchored picture."""
    cx, cy = int(cm[0] * CM), int(cm[1] * CM)
    descr = f' descr="{esc(alt)}"' if alt else ""
    graphic = (
        '<a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic>'
        f'<pic:nvPicPr><pic:cNvPr id="{pic_id}" name="Picture {pic_id}"/><pic:cNvPicPr/></pic:nvPicPr>'
        f'<pic:blipFill><a:blip r:embed="{rid}"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>'
        f'<pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr>'
        "</pic:pic></a:graphicData></a:graphic>"
    )
    doc_pr = f'<wp:docPr id="{pic_id}" name="Picture {pic_id}"{descr}/>'
    if floating:
        wrap, x, y = floating
        frame = (
            '<wp:anchor distT="0" distB="0" distL="114300" distR="114300" simplePos="0" relativeHeight="1" '
            f'behindDoc="{"1" if wrap == "behind" else "0"}" locked="0" layoutInCell="1" allowOverlap="1"><wp:simplePos x="0" y="0"/>'
            f'<wp:positionH relativeFrom="column"><wp:posOffset>{int(x * CM)}</wp:posOffset></wp:positionH>'
            f'<wp:positionV relativeFrom="paragraph"><wp:posOffset>{int(y * CM)}</wp:posOffset></wp:positionV>'
            f'<wp:extent cx="{cx}" cy="{cy}"/>'
            + ("<wp:wrapNone/>" if wrap in ("behind", "front") else f'<wp:{wrap} wrapText="bothSides"/>')
            + f"{doc_pr}{graphic}</wp:anchor>"
        )
    else:
        frame = f'<wp:inline distT="0" distB="0" distL="0" distR="0"><wp:extent cx="{cx}" cy="{cy}"/>{doc_pr}{graphic}</wp:inline>'
    return R(raw=f"<w:drawing>{frame}</w:drawing>")


# Styles: (id, type, name, basedOn, rPr, pPr, extra attributes). Shaped like Word's built-ins.
STYLE_DEFS = [
    ("Normal", "paragraph", "Normal", None, "", "", ' w:default="1"'),
    ("Heading1", "paragraph", "heading 1", "Normal",
     '<w:rFonts w:asciiTheme="majorHAnsi" w:hAnsiTheme="majorHAnsi"/><w:color w:val="2F5496"/><w:sz w:val="32"/>',
     '<w:keepNext/><w:spacing w:before="240" w:after="0"/><w:outlineLvl w:val="0"/>', ""),
    ("Heading2", "paragraph", "heading 2", "Normal",
     '<w:rFonts w:asciiTheme="majorHAnsi" w:hAnsiTheme="majorHAnsi"/><w:color w:val="2F5496"/><w:sz w:val="26"/>',
     '<w:keepNext/><w:spacing w:before="40" w:after="0"/><w:outlineLvl w:val="1"/>', ""),
    ("Title", "paragraph", "Title", "Normal", '<w:rFonts w:asciiTheme="majorHAnsi" w:hAnsiTheme="majorHAnsi"/><w:sz w:val="56"/>',
     '<w:spacing w:after="0" w:line="240" w:lineRule="auto"/>', ""),
    ("ListParagraph", "paragraph", "List Paragraph", "Normal", "", '<w:ind w:left="720"/><w:contextualSpacing/>', ""),
    ("Header", "paragraph", "header", "Normal", "", '<w:spacing w:after="0" w:line="240" w:lineRule="auto"/>', ""),
    ("Footer", "paragraph", "footer", "Normal", "", '<w:spacing w:after="0" w:line="240" w:lineRule="auto"/>', ""),
    ("FootnoteText", "paragraph", "footnote text", "Normal", '<w:sz w:val="20"/>', '<w:spacing w:after="0" w:line="240" w:lineRule="auto"/>', ""),
    ("CommentText", "paragraph", "annotation text", "Normal", '<w:sz w:val="20"/>', '<w:spacing w:line="240" w:lineRule="auto"/>', ""),
    ("DefaultParagraphFont", "character", "Default Paragraph Font", None, "", "", ' w:default="1"'),
    ("Strong", "character", "Strong", "DefaultParagraphFont", "<w:b/><w:bCs/>", "", ""),
    ("Emphasis", "character", "Emphasis", "DefaultParagraphFont", "<w:i/><w:iCs/>", "", ""),
    ("Hyperlink", "character", "Hyperlink", "DefaultParagraphFont", '<w:color w:val="0563C1"/><w:u w:val="single"/>', "", ""),
    ("FootnoteReference", "character", "footnote reference", "DefaultParagraphFont", '<w:vertAlign w:val="superscript"/>', "", ""),
    ("CommentReference", "character", "annotation reference", "DefaultParagraphFont", '<w:sz w:val="16"/>', "", ""),
    ("TableNormal", "table", "Normal Table", None, "", "", ' w:default="1"'),
    ("TableGrid", "table", "Table Grid", "TableNormal", "", "", ""),
]
DEFAULT_RPR = '<w:rFonts w:asciiTheme="minorHAnsi" w:hAnsiTheme="minorHAnsi"/><w:sz w:val="22"/><w:szCs w:val="22"/><w:lang w:val="en-GB"/>'
DEFAULT_PPR = '<w:spacing w:after="160" w:line="259" w:lineRule="auto"/>'


def styles_xml(change=None, add=(), default_rpr=DEFAULT_RPR, default_ppr=DEFAULT_PPR, ids=None):
    """The styles part. `change` maps a style id to fields to replace (name, based, rpr, ppr);
    `add` appends definitions; `ids` renames style ids (old id -> new id)."""
    change, ids = change or {}, ids or {}
    out = [f'<w:styles {NS}><w:docDefaults><w:rPrDefault><w:rPr>{default_rpr}</w:rPr></w:rPrDefault>'
           f"<w:pPrDefault><w:pPr>{default_ppr}</w:pPr></w:pPrDefault></w:docDefaults>"]
    for sid, kind, name, based, r, p, attrs in list(STYLE_DEFS) + list(add):
        c = change.get(sid, {})
        name, based, r, p = c.get("name", name), c.get("based", based), c.get("rpr", r), c.get("ppr", p)
        x = f'<w:style w:type="{kind}"{attrs} w:styleId="{ids.get(sid, sid)}"><w:name w:val="{name}"/>'
        if based:
            x += f'<w:basedOn w:val="{ids.get(based, based)}"/>'
        if kind == "paragraph" and sid != "Normal":
            x += f'<w:next w:val="{ids.get("Normal", "Normal")}"/>'
        x += "<w:qFormat/>" + (f"<w:pPr>{p}</w:pPr>" if p else "") + (f"<w:rPr>{r}</w:rPr>" if r else "") + "</w:style>"
        out.append(x)
    return XML + "".join(out) + "</w:styles>"


def numbering_xml(formats=None, order=(0, 1), num_ids=(1, 2)):
    """Two lists: bullets and a decimal outline. `formats` overrides numFmt per (list, level);
    `order` and `num_ids` let a case renumber the definitions without changing what they mean."""
    formats = formats or {}
    defs = {}
    for a, base in ((0, "bullet"), (1, "decimal")):
        lvls = ""
        for lvl in range(3):
            fmt = formats.get((a, lvl), base)
            text = "•" if fmt == "bullet" else f"%{lvl + 1}."
            lvls += (f'<w:lvl w:ilvl="{lvl}"><w:start w:val="1"/><w:numFmt w:val="{fmt}"/><w:lvlText w:val="{text}"/><w:lvlJc w:val="left"/>'
                     f'<w:pPr><w:ind w:left="{720 * (lvl + 1)}" w:hanging="360"/></w:pPr></w:lvl>')
        defs[a] = lvls
    out = f"<w:numbering {NS}>"
    for position, a in enumerate(order):
        out += f'<w:abstractNum w:abstractNumId="{position}"><w:multiLevelType w:val="hybridMultilevel"/>{defs[a]}</w:abstractNum>'
    for a, num_id in enumerate(num_ids):
        out += f'<w:num w:numId="{num_id}"><w:abstractNumId w:val="{order.index(a)}"/></w:num>'
    return XML + out + "</w:numbering>"


THEME = (XML + '<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="Office Theme"><a:themeElements>'
         '<a:clrScheme name="Office"><a:dk1><a:sysClr val="windowText" lastClr="000000"/></a:dk1><a:lt1><a:sysClr val="window" lastClr="FFFFFF"/></a:lt1>'
         '<a:dk2><a:srgbClr val="44546A"/></a:dk2><a:lt2><a:srgbClr val="E7E6E6"/></a:lt2><a:accent1><a:srgbClr val="4472C4"/></a:accent1>'
         '<a:accent2><a:srgbClr val="ED7D31"/></a:accent2><a:accent3><a:srgbClr val="A5A5A5"/></a:accent3><a:accent4><a:srgbClr val="FFC000"/></a:accent4>'
         '<a:accent5><a:srgbClr val="5B9BD5"/></a:accent5><a:accent6><a:srgbClr val="70AD47"/></a:accent6><a:hlink><a:srgbClr val="0563C1"/></a:hlink>'
         '<a:folHlink><a:srgbClr val="954F72"/></a:folHlink></a:clrScheme><a:fontScheme name="Office">'
         '<a:majorFont><a:latin typeface="Calibri Light"/><a:ea typeface=""/><a:cs typeface=""/></a:majorFont>'
         '<a:minorFont><a:latin typeface="Calibri"/><a:ea typeface=""/><a:cs typeface=""/></a:minorFont></a:fontScheme>'
         '<a:fmtScheme name="Office"><a:fillStyleLst/><a:lnStyleLst/><a:effectStyleLst/><a:bgFillStyleLst/></a:fmtScheme></a:themeElements></a:theme>')
CORE = (XML + '<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" '
        'xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/" '
        'xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><dc:creator>xdiffy corpus</dc:creator>'
        '<dcterms:created xsi:type="dcterms:W3CDTF">2020-01-01T00:00:00Z</dcterms:created></cp:coreProperties>')
A4 = dict(w=11906, h=16838, margins=(1440, 1440, 1440, 1440))


def sect_pr(refs="", page=A4, title_page=False):
    top, right, bottom, left = page["margins"]
    orient = ' w:orient="landscape"' if page["w"] > page["h"] else ""
    return (f'<w:sectPr>{refs}<w:pgSz w:w="{page["w"]}" w:h="{page["h"]}"{orient}/>'
            f'<w:pgMar w:top="{top}" w:right="{right}" w:bottom="{bottom}" w:left="{left}" w:header="708" w:footer="708" w:gutter="0"/>'
            + ("<w:titlePg/>" if title_page else "") + "</w:sectPr>")


def note_part(kind, notes):
    """footnotes.xml / endnotes.xml: the two separators Word always writes, then the notes."""
    root = kind + "s"
    x = (f'<w:{root} {NS}><w:{kind} w:type="separator" w:id="-1"><w:p><w:r><w:separator/></w:r></w:p></w:{kind}>'
         f'<w:{kind} w:type="continuationSeparator" w:id="0"><w:p><w:r><w:continuationSeparator/></w:r></w:p></w:{kind}>')
    mark = R(raw=f"<w:{kind}Ref/>", rstyle="FootnoteReference")
    for note_id, content in notes.items():
        paras = [content] if isinstance(content, str) else list(content)
        body = ""
        for k, para in enumerate(paras):
            lead = (mark + R(" ")) if k == 0 else ""
            inner = para if para.startswith("<") else R(para)
            body += f'<w:p><w:pPr><w:pStyle w:val="FootnoteText"/></w:pPr>{lead}{inner}</w:p>'
        x += f'<w:{kind} w:id="{note_id}">{body}</w:{kind}>'
    return XML + x + f"</w:{root}>"


def comments_part(comments):
    x = f"<w:comments {NS}>"
    for comment_id, (author, content) in comments.items():
        paras = [content] if isinstance(content, str) else list(content)
        body = ""
        for k, para in enumerate(paras):
            lead = R(raw="<w:annotationRef/>", rstyle="CommentReference") if k == 0 else ""
            inner = para if para.startswith("<") else R(para)
            body += f'<w:p><w:pPr><w:pStyle w:val="CommentText"/></w:pPr>{lead}{inner}</w:p>'
        initials = "".join(w[0] for w in author.split()) if author else ""
        x += f'<w:comment w:id="{comment_id}" w:author="{esc(author)}" w:date="2020-01-01T00:00:00Z" w:initials="{initials}">{body}</w:comment>'
    return XML + x + "</w:comments>"


def zip_parts(parts, stored=False):
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as z:
        for name, body in parts.items():
            info = zipfile.ZipInfo(name, date_time=STAMP)
            info.compress_type = zipfile.ZIP_STORED if stored else zipfile.ZIP_DEFLATED
            info.external_attr = 0o644 << 16
            z.writestr(info, body if isinstance(body, bytes) else body.encode("utf-8"))
    return out.getvalue()


def docx(*body, styles=None, numbering=None, headers=None, footers=None, footnotes=None, endnotes=None, comments=None, links=None,
         media=None, page=A4, title_page=False, even_pages=False, settings="", sect_refs="", extra_story=None, post=None, stored=False,
         main="word/document.xml", raw_parts=None):
    """Assemble a .docx.

    headers/footers: {"default" | "first" | "even": [paragraph XML, ...]}
    footnotes/endnotes: {id: "text" | [paragraphs]}        comments: {id: (author, "text" | [paragraphs])}
    links: {rId: url}        media: {rId: (file name, bytes)}
    extra_story: {rId: (part name, "hdr" | "ftr", [paragraphs], {rId: (file name, bytes)})} for references a case writes itself
    post: function(parts dict) -> parts dict, applied last (for "saved differently" variants)
    """
    rels = [("rIdS", "styles", "styles.xml"), ("rIdT", "theme", "theme/theme1.xml"), ("rIdG", "settings", "settings.xml")]
    overrides = [("/word/document.xml" if main == "word/document.xml" else "/" + main, CT + ".document.main+xml"),
                 ("/word/styles.xml", CT + ".styles+xml"), ("/word/settings.xml", CT + ".settings+xml"),
                 ("/word/theme/theme1.xml", "application/vnd.openxmlformats-officedocument.theme+xml")]
    parts = {}
    refs = sect_refs
    story_parts = {}
    for what, tag, group in (("header", "hdr", headers or {}), ("footer", "ftr", footers or {})):
        for n, (kind, paras) in enumerate(group.items(), 1):
            rid, name = f"rId{what[0].upper()}{n}", f"{what}{n}.xml"
            refs += f'<w:{what}Reference w:type="{kind}" r:id="{rid}"/>'
            story_parts[rid] = (name, tag, paras, {})
    story_parts.update(extra_story or {})
    for rid, (name, tag, paras, story_media) in story_parts.items():
        what = "header" if tag == "hdr" else "footer"
        rels.append((rid, what, name))
        overrides.append((f"/word/{name}", CT + f".{what}+xml"))
        parts[f"word/{name}"] = XML + f"<w:{tag} {NS}>{''.join(paras)}</w:{tag}>"
        if story_media:
            inner = "".join(f'<Relationship Id="{i}" Type="{REL}/image" Target="media/{f}"/>' for i, (f, _) in story_media.items())
            parts[f"word/_rels/{name}.rels"] = XML + f'<Relationships xmlns="{PKG_REL}">{inner}</Relationships>'
            for f, data in story_media.values():
                parts[f"word/media/{f}"] = data
    if numbering is not None:
        rels.append(("rIdN", "numbering", "numbering.xml"))
        overrides.append(("/word/numbering.xml", CT + ".numbering+xml"))
        parts["word/numbering.xml"] = numbering
    for kind, notes in (("footnote", footnotes), ("endnote", endnotes)):
        if notes is not None:
            rels.append((f"rId{kind}", kind + "s", kind + "s.xml"))
            overrides.append((f"/word/{kind}s.xml", CT + f".{kind}s+xml"))
            parts[f"word/{kind}s.xml"] = note_part(kind, notes)
    if comments is not None:
        rels.append(("rIdC", "comments", "comments.xml"))
        overrides.append(("/word/comments.xml", CT + ".comments+xml"))
        parts["word/comments.xml"] = comments_part(comments)
    rel_xml = "".join(f'<Relationship Id="{i}" Type="{REL}/{t}" Target="{target}"/>' for i, t, target in rels)
    for rid, url in (links or {}).items():
        rel_xml += f'<Relationship Id="{rid}" Type="{REL}/hyperlink" Target="{esc(url)}" TargetMode="External"/>'
    for rid, (name, data) in (media or {}).items():
        rel_xml += f'<Relationship Id="{rid}" Type="{REL}/image" Target="media/{name}"/>'
        parts[f"word/media/{name}"] = data
    types = (f'<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
             '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
             '<Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/>'
             '<Default Extension="jpeg" ContentType="image/jpeg"/>'
             + "".join(f'<Override PartName="{p}" ContentType="{c}"/>' for p, c in overrides)
             + '<Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/></Types>')
    main_dir, main_file = main.rsplit("/", 1)
    package = {
        "[Content_Types].xml": XML + types,
        "_rels/.rels": XML + f'<Relationships xmlns="{PKG_REL}"><Relationship Id="rId1" Type="{REL}/officeDocument" Target="{main}"/>'
                             f'<Relationship Id="rId2" Type="{PKG_REL}/metadata/core-properties" Target="docProps/core.xml"/></Relationships>',
        main: XML + f"<w:document {NS}><w:body>{''.join(body)}{sect_pr(refs, page, title_page)}</w:body></w:document>",
        f"{main_dir}/_rels/{main_file}.rels": XML + f'<Relationships xmlns="{PKG_REL}">{rel_xml}</Relationships>',
        "word/styles.xml": styles or styles_xml(),
        "word/settings.xml": XML + f"<w:settings {NS}>{'<w:evenAndOddHeaders/>' if even_pages else ''}{settings}</w:settings>",
        "word/theme/theme1.xml": THEME,
    }
    package.update(parts)
    package.update(raw_parts or {})
    package["docProps/core.xml"] = CORE
    if post:
        package = post(package)
    return zip_parts(package, stored)


def retag(parts, fn, only=None):
    """Apply `fn` to the text of every XML part under word/ (or just the ones named)."""
    out = {}
    for name, body in parts.items():
        wanted = name.startswith("word/") and name.endswith(".xml") and not name.startswith("word/theme") if only is None else name in only
        out[name] = fn(body) if wanted and isinstance(body, str) else body
    return out


# --------------------------------------------------------------------------
# A small project plan used by most cases.

INTRO = "This plan describes how the migration will be carried out and who is responsible for each step."
SCOPE = "The project covers the billing system and the customer portal."
OUT = "Reporting dashboards are out of scope for this phase."
DEADLINE = "The deadline for the first milestone is Friday 14 March."
REVIEW = "Progress is reviewed every two weeks by the steering committee."
RISK = "The main risk is a delay in the delivery of the new servers."
BUDGET = "The approved budget is 120,000 euros including contingency."
TEAM = "The core team consists of four engineers and one project manager."


def plan(intro=None, scope=None, timeline=None, risks=None, title="Migration Plan", after=()):
    """Body of the plan. Paragraph numbers: 1 title, 2 intro, 3 "1 Scope", 4-5, 6 "2 Timeline", 7-8, 9 "3 Risks", 10-11."""
    pick = lambda given, default: default if given is None else given
    return [
        P(title, style="Title"),
        *pick(intro, [P(INTRO)]),
        H("1 Scope"), *pick(scope, [P(SCOPE), P(OUT)]),
        H("2 Timeline"), *pick(timeline, [P(DEADLINE), P(REVIEW)]),
        H("3 Risks"), *pick(risks, [P(RISK), P(BUDGET)]),
        *after,
    ]


def doc(**kw):
    """The plan as a .docx; keyword arguments go to plan() or docx() as they fit."""
    plan_keys = {"intro", "scope", "timeline", "risks", "title", "after"}
    return docx(*plan(**{k: v for k, v in kw.items() if k in plan_keys}), **{k: v for k, v in kw.items() if k not in plan_keys})


def note(*paragraphs, **kw):
    """A short document: just these paragraphs (strings or XML)."""
    return docx(*[p if p.startswith("<w:") else P(p) for p in paragraphs], **kw)


def split_runs(text, at):
    """`text` cut into separate runs at the given offsets."""
    cuts = [0, *at, len(text)]
    return "".join(R(text[a:b]) for a, b in zip(cuts, cuts[1:]))


# --------------------------------------------------------------------------
# content-: the text itself


def timeline(deadline=DEADLINE, review=REVIEW):
    return [P(deadline), P(review)]


case("content-word-replaced", "One word of one paragraph replaced.",
     doc(), doc(timeline=timeline(DEADLINE.replace("Friday", "Monday"))),
     expect=["paragraphs: 1 changed", "@@ body › 2 Timeline @@", "~ ¶7: The deadline for the first milestone is [-Friday-]{+Monday+} 14 March."],
     absent=["format", "+ ¶", "- ¶", "styles"])
case("content-word-inserted", "One word inserted into a sentence.",
     doc(), doc(scope=[P(SCOPE.replace("customer portal", "new customer portal")), P(OUT)]),
     expect=["paragraphs: 1 changed", "~ ¶4: The project covers the billing system and the {+new +}customer portal."], absent=["[-"])
case("content-word-deleted", "One word deleted from a sentence.",
     doc(), doc(risks=[P(RISK.replace("main risk", "risk")), P(BUDGET)]),
     expect=["paragraphs: 1 changed", "@@ body › 3 Risks @@", "~ ¶10: The [-main -]risk is a delay"], absent=["{+"])
case("content-phrase-rewritten", "Two neighbouring words replaced: reported as one phrase, not as two changes split by a space.",
     note(TEAM), note(TEAM.replace("four engineers", "six developers")),
     expect=["~ ¶1: The core team consists of [-four engineers-]{+six developers+} and one project manager."], absent=["[-four-]"])
case("content-two-separate-edits", "Two edits far apart in one paragraph stay two edits.",
     note(TEAM), note(TEAM.replace("core", "extended").replace("one project", "two project")),
     expect=["~ ¶1: The [-core-]{+extended+} team consists of four engineers and [-one-]{+two+} project manager.", "paragraphs: 1 changed"])
case("content-number-edit", "A number with a thousands separator changes: it is one word, not three.",
     doc(), doc(risks=[P(RISK), P(BUDGET.replace("120,000", "150,000"))]),
     expect=["~ ¶11: The approved budget is [-120,000-]{+150,000+} euros including contingency."])
case("content-decimal-edit", "A decimal number changes as a whole.",
     note("The service fee is 9.5 percent of the invoice total."), note("The service fee is 9.75 percent of the invoice total."),
     expect=["[-9.5-]{+9.75+} percent"])
case("content-punctuation-edit", "Only punctuation changes.",
     note("Payment is due within 30 days."), note("Payment is due within 30 days, without exception."),
     expect=["~ ¶1: Payment is due within 30 days{+, without exception+}."], absent=["[-"])
case("content-case-change", "Only the capitalisation of a word changes.",
     doc(), doc(scope=[P(SCOPE.replace("billing system", "Billing System")), P(OUT)]),
     expect=["[-billing system-]{+Billing System+}", "paragraphs: 1 changed"])
case("content-double-space", "A second space typed between two words is a (small) text change.",
     note("Payment is due within 30 days."), note("Payment is due  within 30 days."),
     expect=["paragraphs: 1 changed", "~ ¶1: Payment is due[- -]{+  +}within 30 days."])
case("content-paragraph-added", "A paragraph inserted between two others.",
     doc(), doc(scope=[P(SCOPE), P(TEAM), P(OUT)]),
     expect=["paragraphs: 1 added", "@@ body › 1 Scope @@", "+ ¶5: " + TEAM], absent=["~ ¶", "- ¶"])
case("content-paragraph-removed", "A paragraph deleted.",
     doc(), doc(scope=[P(SCOPE)]),
     expect=["paragraphs: 1 removed", "- ¶5: " + OUT], absent=["~ ¶", "+ ¶"])
case("content-paragraph-appended", "A paragraph added at the very end.",
     doc(), doc(after=[P(TEAM)]),
     expect=["paragraphs: 1 added", "@@ body › 3 Risks @@", "+ ¶12: " + TEAM])
case("content-paragraph-rewritten", "A paragraph replaced by an unrelated one: a removal and an addition, not a word-by-word muddle.",
     doc(), doc(timeline=[P(TEAM), P(REVIEW)]),
     expect=["paragraphs: 1 added, 1 removed", "- ¶7: " + DEADLINE, "+ ¶7: " + TEAM], absent=["[-"])
case("content-empty-paragraph-added", "An empty paragraph (a blank line) added.",
     doc(), doc(scope=[P(SCOPE), P(), P(OUT)]),
     expect=["paragraphs: 1 added", "+ ¶5: (empty paragraph)"])
case("content-unicode", "Accents, CJK and emoji in changed text.",
     note("Zoë Müller — Geschäftsführerin, 東京支社", "Thanks 🙏 for the review"), note("Zoë Müller — Geschäftsführerin, 大阪支社", "Thanks 🎉 for the review"),
     expect=["[-東京-]{+大阪+}支社", "Thanks [-🙏-]{+🎉+} for the review", "paragraphs: 2 changed"])
LONG = " ".join(f"Clause {n} sets out the obligations of the supplier regarding item {n}." for n in range(1, 13))
case("content-long-paragraph-clipped", "One word changed deep inside a long paragraph: the unchanged text far from it is elided.",
     note(LONG), note(LONG.replace("regarding item 7.", "concerning item 7.")),
     expect=["paragraphs: 1 changed", "[-regarding-]{+concerning+}", "~ ¶1: …", "item 7. Clause 8"], absent=["Clause 1 sets", "item 12."])
case("content-long-paragraph-added", "A very long added paragraph is clipped like a long cell value.",
     note("Terms"), note("Terms", LONG),
     expect=["+ ¶2: Clause 1 sets out", "…"], absent=["item 12."])
case("content-tab-and-line-break", "Tabs and manual line breaks are part of the text.",
     note("Name:\tDana Reviewer\nRole:\tAuditor"), note("Name:\tDana Reviewer\nRole:\tLead auditor"),
     expect=["~ ¶1: Name:\\tDana Reviewer\\nRole:\\t[-Auditor-]{+Lead auditor+}"])
case("content-line-break-added", "A manual line break inserted in the middle of a sentence.",
     note("Payment is due within 30 days."), note("Payment is due\nwithin 30 days."),
     expect=["Payment is due[- -]{+\\n+}within 30 days."])
case("content-xml-characters", "Text full of characters XML has to escape.",
     note('Use <b> & "quotes" when x > 1'), note('Use <i> & "quotes" when x > 2'),
     expect=['~ ¶1: Use <[-b-]{+i+}> & "quotes" when x > [-1-]{+2+}'])
case("content-no-break-hyphen", "An ordinary hyphen replaced by a non-breaking one.",
     note("A well-known problem."), docx(P(R("A well"), R(raw="<w:noBreakHyphen/>"), R("known problem."))),
     expect=["paragraphs: 1 changed", "~ ¶1: A well[---]{+‑+}known problem."])
case("content-page-break-added", "A page break inserted before a section.",
     doc(), doc(timeline=[P(R(raw='<w:br w:type="page"/>')), P(DEADLINE), P(REVIEW)]),
     expect=["paragraphs: 1 added", "[page break]"], absent=["~ ¶"])
case("content-hyperlink-text-edited", "The visible text of a hyperlink changes; its target does not.",
     note(P("See ", LINK("rIdL1", "the project wiki"), " for details."), links={"rIdL1": "https://wiki.example.com/plan"}),
     note(P("See ", LINK("rIdL1", "the project handbook"), " for details."), links={"rIdL1": "https://wiki.example.com/plan"}),
     expect=["~ ¶1: See the project [-wiki-]{+handbook+} for details.", "paragraphs: 1 changed"], absent=["format", "link"])
case("content-field-result-edited", "The stored result of a cross-reference field changes: fields that are content are compared.",
     note(P("As agreed in ", FIELD("REF _Ref123 \\h", "section 2"), ", the work starts in May.")),
     note(P("As agreed in ", FIELD("REF _Ref123 \\h", "section 3"), ", the work starts in May.")),
     expect=["As agreed in section [-2-]{+3+}, the work starts in May."], absent=["REF"])
case("content-math-edited", "An equation changes.",
     note(P("Total: ", '<m:oMath><m:r><m:t>a+b=c</m:t></m:r></m:oMath>')), note(P("Total: ", '<m:oMath><m:r><m:t>a+b=d</m:t></m:r></m:oMath>')),
     expect=["Total: a+b=[-c-]{+d+}"])
case("content-symbol-edited", "A symbol-font character (w:sym) changes.",
     note(P(R("Status "), R(raw='<w:sym w:font="Wingdings" w:char="F0FC"/>'))), note(P(R("Status "), R(raw='<w:sym w:font="Wingdings" w:char="F0FB"/>'))),
     expect=["paragraphs: 1 changed", "~ ¶1: Status [symbol Wingdings [-F0FC-]{+F0FB+}]"])
case("content-everything-replaced", "No paragraph survives: everything old is removed, everything new is added.",
     note(SCOPE, OUT, DEADLINE), note(REVIEW, RISK, BUDGET),
     expect=["paragraphs: 3 added, 3 removed", "- ¶1: " + SCOPE, "+ ¶3: " + BUDGET], absent=["~ ¶", "> ¶"])
case("content-many-paragraphs-one-edit", "Three hundred paragraphs, one of them edited.",
     note(*[f"Requirement {n}: the system shall log event type {n} with a timestamp." for n in range(1, 301)]),
     note(*[f"Requirement {n}: the system shall log event type {n} with a {'UTC ' if n == 217 else ''}timestamp." for n in range(1, 301)]),
     expect=["paragraphs: 1 changed", "~ ¶217: …217: the system shall log event type 217 with a {+UTC +}timestamp."], absent=["¶216", "¶218"])
case("content-identical-rebuild", "The same document generated twice.", doc(), doc(), **NO_DIFF)
case("content-file-added", "The old side is empty (a newly added file, as git passes /dev/null).", b"", doc(),
     expect=["@@ body (added) @@", "+ ¶1: Migration Plan", "+ ¶11: " + BUDGET, "paragraphs: 11 added"], absent=["document", "styles", "page size"])
case("content-file-deleted", "The new side is empty (a deleted file).", doc(), b"",
     expect=["@@ body (removed) @@", "- ¶1: Migration Plan", "paragraphs: 11 removed"], absent=["page size"])

# --------------------------------------------------------------------------
# structure-: paragraphs moved, split, merged; headings and the hunks they title

case("structure-paragraph-moved-down", "A paragraph moved from the first section to the last, unchanged.",
     doc(), doc(scope=[P(OUT)], risks=[P(RISK), P(SCOPE), P(BUDGET)]),
     expect=["paragraphs: 1 moved", "@@ body › 3 Risks @@", "> ¶10 (moved from ¶4): " + SCOPE], absent=["+ ¶", "- ¶", "~ ¶"])
case("structure-paragraph-moved-up", "A paragraph moved from the end to the beginning.",
     doc(), doc(intro=[P(INTRO), P(BUDGET)], risks=[P(RISK)]),
     expect=["paragraphs: 1 moved", "> ¶3 (moved from ¶11): " + BUDGET], absent=["+ ¶", "- ¶"])
case("structure-adjacent-paragraphs-swapped", "Two neighbouring paragraphs trade places: one of them moved.",
     doc(), doc(timeline=[P(REVIEW), P(DEADLINE)]),
     expect=["paragraphs: 1 moved", "(moved from ¶"], absent=["+ ¶", "- ¶"])
case("structure-short-paragraph-not-a-move", "A two-word paragraph disappears in one place and appears in another: too short to call a move.",
     note("Not applicable.", SCOPE, OUT, DEADLINE), note(SCOPE, OUT, DEADLINE, "Not applicable."),
     expect=["paragraphs: 1 added, 1 removed", "- ¶1: Not applicable.", "+ ¶4: Not applicable."], absent=["> ¶"])
case("structure-moved-and-edited", "A paragraph moved and reworded at once is a removal and an addition: only identical text counts as moved.",
     doc(), doc(scope=[P(OUT)], risks=[P(RISK), P(SCOPE.replace("billing", "invoicing")), P(BUDGET)]),
     expect=["paragraphs: 1 added, 1 removed", "- ¶4: " + SCOPE, "+ ¶10: The project covers the invoicing system"], absent=["> ¶"])
case("structure-moved-and-reformatted", "A paragraph moved and made bold: one move, one formatting change.",
     doc(), doc(scope=[P(OUT)], risks=[P(RISK), P(R(SCOPE, b=True)), P(BUDGET)]),
     expect=["paragraphs: 1 moved", "formatting: 1 change", "> ¶10 (moved from ¶4): " + SCOPE, "~ format ¶10: bold off → on"])
case("structure-section-moved", "A heading and its two paragraphs moved below the next section. The paragraphs are moves; the two-word heading is too short to be called one.",
     doc(), docx(P("Migration Plan", style="Title"), P(INTRO), H("2 Timeline"), P(DEADLINE), P(REVIEW), H("1 Scope"), P(SCOPE), P(OUT),
                 H("3 Risks"), P(RISK), P(BUDGET)),
     expect=["paragraphs: 1 added, 1 removed, 2 moved", "- ¶3: 1 Scope", "+ ¶6: 1 Scope", "> ¶7 (moved from ¶4): " + SCOPE, "> ¶8 (moved from ¶5): " + OUT],
     absent=["~ ¶"])
case("structure-heading-added", "A new section: heading and paragraph. The hunk is titled by the new heading.",
     doc(), doc(after=[H("4 Team"), P(TEAM)]),
     expect=["paragraphs: 2 added", "@@ body › 4 Team @@", "+ ¶12: 4 Team", "+ ¶13: " + TEAM])
case("structure-heading-renamed", "A heading reworded: the change is listed under its new title.",
     docx(*[x.replace("1 Scope", "1 Scope of the project") for x in plan()]), docx(*[x.replace("1 Scope", "1 Coverage of the project") for x in plan()]),
     expect=["paragraphs: 1 changed", "@@ body › 1 Coverage of the project @@", "~ ¶3: 1 [-Scope-]{+Coverage+} of the project"])
case("structure-short-heading-renamed", "A two-word heading with one word replaced shares too little to be called an edit: removed and added.",
     doc(), docx(*[x.replace("1 Scope", "1 Coverage") for x in plan()]),
     expect=["paragraphs: 1 added, 1 removed", "- ¶3: 1 Scope", "+ ¶3: 1 Coverage"], absent=["[-Scope-]"])
case("structure-hunks-follow-headings", "Edits under two headings come out as two hunks, each titled by its heading.",
     doc(), doc(scope=[P(SCOPE), P(OUT.replace("this phase", "phase one"))], risks=[P(RISK.replace("servers", "routers")), P(BUDGET)]),
     expect=["paragraphs: 2 changed", "@@ body › 1 Scope @@\n~ ¶5:", "@@ body › 3 Risks @@\n~ ¶10:"], absent=["2 Timeline"])
case("structure-change-before-first-heading", "A change above the first heading has no section to name.",
     doc(), doc(intro=[P(INTRO.replace("each step", "every step"))]),
     expect=["@@ body @@\n~ ¶2:", "[-each-]{+every+} step."], absent=["›"])
case("structure-subheading-titles-hunk", "The nearest heading above a change titles its hunk, at whatever level.",
     docx(*plan(scope=[P(SCOPE), H("1.1 Exclusions", level=2), P(OUT)])), docx(*plan(scope=[P(SCOPE), H("1.1 Exclusions", level=2), P(OUT.replace("dashboards", "tools"))])),
     expect=["@@ body › 1.1 Exclusions @@", "Reporting [-dashboards-]{+tools+} are out of scope"])
case("structure-paragraph-split", "One paragraph split into two at a sentence boundary.",
     note("The deadline is Friday. The review happens on the Monday after it. Everyone must attend."),
     note("The deadline is Friday.", "The review happens on the Monday after it. Everyone must attend."),
     expect=["paragraphs: 1 changed, 1 added"])
case("structure-paragraphs-merged", "Two paragraphs joined into one.",
     note("The deadline is Friday.", "The review happens on the Monday after it. Everyone must attend."),
     note("The deadline is Friday. The review happens on the Monday after it. Everyone must attend."),
     expect=["paragraphs: 1 changed, 1 removed"])
case("structure-duplicate-paragraphs", "A document full of identical lines gains one more: exactly one addition.",
     note("Agenda", "To be confirmed.", "To be confirmed.", "To be confirmed.", "Any other business"),
     note("Agenda", "To be confirmed.", "To be confirmed.", "To be confirmed.", "To be confirmed.", "Any other business"),
     expect=["paragraphs: 1 added"], absent=["~ ¶", "- ¶", "> ¶"])
case("structure-insert-next-to-edit", "A paragraph inserted directly above one that is edited: the edit is still an edit.",
     doc(), doc(timeline=[P(TEAM), P(DEADLINE.replace("Friday", "Monday")), P(REVIEW)]),
     expect=["paragraphs: 1 changed, 1 added", "+ ¶7: " + TEAM, "~ ¶8: The deadline for the first milestone is [-Friday-]{+Monday+} 14 March."])
case("structure-block-inserted", "Five paragraphs inserted together.",
     doc(), doc(scope=[P(SCOPE), *[P(f"Workstream {n} is owned by team {n} and reports monthly.") for n in range(1, 6)], P(OUT)]),
     expect=["paragraphs: 5 added", "+ ¶5: Workstream 1", "+ ¶9: Workstream 5"], absent=["~ ¶", "- ¶"])
case("structure-all-body-text-removed", "Everything but the headings deleted.",
     doc(), doc(intro=[], scope=[], timeline=[], risks=[]),
     expect=["paragraphs: 7 removed", "- ¶2: This plan describes", "@@ body › 3 Risks @@"], absent=["+ ¶", "~ ¶"])
case("structure-removed-from-two-sections", "Paragraphs deleted in two sections: each removal is listed under its own (old) heading.",
     doc(), doc(scope=[P(SCOPE)], risks=[P(RISK)]),
     expect=["paragraphs: 2 removed", "@@ body › 1 Scope @@\n- ¶5:", "@@ body › 3 Risks @@\n- ¶11:"])
case("structure-similar-paragraphs-one-edited", "Near-identical paragraphs, one edited: the edit lands on the right one.",
     note(*[f"Server {n} is hosted in the Frankfurt data centre and backed up nightly." for n in range(1, 7)]),
     note(*[f"Server {n} is hosted in the {'Dublin' if n == 4 else 'Frankfurt'} data centre and backed up nightly." for n in range(1, 7)]),
     expect=["paragraphs: 1 changed", "~ ¶4: Server 4 is hosted in the [-Frankfurt-]{+Dublin+} data centre"], absent=["¶3", "¶5"])

# --------------------------------------------------------------------------
# format-: how the text looks, with the text unchanged


def deadline_with(**fmt):
    """The plan with "Friday" in the deadline paragraph formatted."""
    return doc(timeline=[P("The deadline for the first milestone is ", R("Friday", **fmt), " 14 March."), P(REVIEW)])


case("format-bold-word", "One word made bold.",
     doc(), deadline_with(b=True),
     expect=["formatting: 1 change", "@@ body › 2 Timeline @@", '~ format ¶7 "Friday": bold off → on'], absent=["paragraphs", "~ ¶7:"])
case("format-bold-removed", "Bold taken off a word.",
     deadline_with(b=True), doc(), expect=['~ format ¶7 "Friday": bold on → off'])
case("format-italic-underline-strike", "Italic, underline and strike-through applied to one word.",
     doc(), deadline_with(i=True, u=True, strike=True),
     expect=['~ format ¶7 "Friday": italic off → on; underline none → single; strike off → on', "formatting: 1 change"])
case("format-underline-kind", "A single underline becomes a double one.",
     deadline_with(u=True), deadline_with(u="double"), expect=['~ format ¶7 "Friday": underline single → double'])
case("format-colour-and-highlight", "A word turned red and highlighted yellow.",
     doc(), deadline_with(color="FF0000", hl="yellow"),
     expect=['~ format ¶7 "Friday": color auto → FF0000; highlight none → yellow'])
case("format-shading", "A word given a shaded background.",
     doc(), deadline_with(shade="D9D9D9"), expect=['~ format ¶7 "Friday": shading none → D9D9D9'])
case("format-font-and-size", "A word set in another font and size.",
     doc(), deadline_with(font="Georgia", size=14),
     expect=['~ format ¶7 "Friday": font Calibri → Georgia; size 11pt → 14pt'])
case("format-half-point-size", "A size of ten and a half points.",
     doc(), deadline_with(size=10.5), expect=["size 11pt → 10.5pt"])
case("format-superscript", "A word raised to superscript.",
     note(P("Delivered on the 1", R("st"), " of May.")), note(P("Delivered on the 1", R("st", vert="superscript"), " of May.")),
     expect=['~ format ¶1 "st": position baseline → superscript'])
case("format-caps-and-hidden", "Small caps, all caps and hidden text.",
     note(P("Notice: ", R("internal"), " use ", R("only"), ". ", R("Draft 3"))),
     note(P("Notice: ", R("internal", smallcaps=True), " use ", R("only", caps=True), ". ", R("Draft 3", hidden=True))),
     expect=['"internal": small-caps off → on', '"only": caps off → on', '"Draft 3": hidden off → on', "formatting: 3 changes"])
case("format-whole-paragraph-bold", "A whole paragraph made bold: reported for the paragraph, without quoting all of it.",
     doc(), doc(timeline=[P(R(DEADLINE, b=True)), P(REVIEW)]),
     expect=["~ format ¶7: bold off → on", "formatting: 1 change"], absent=['"The deadline'])
case("format-phrase-in-two-runs", "Two neighbouring words made bold, saved as two runs: one change, quoted once.",
     doc(), doc(timeline=[P("The deadline for the ", R("first", b=True), R(" ", b=True), R("milestone", b=True), " is Friday 14 March."), P(REVIEW)]),
     expect=['~ format ¶7 "first milestone": bold off → on', "formatting: 1 change"])
case("format-two-words-apart", "Two words far apart made bold: two changes.",
     doc(), doc(timeline=[P("The ", R("deadline", b=True), " for the first milestone is ", R("Friday", b=True), " 14 March."), P(REVIEW)]),
     expect=['~ format ¶7 "deadline": bold off → on', '~ format ¶7 "Friday": bold off → on', "formatting: 2 changes"])
case("format-words-either-side-of-a-blank", "Two bold words with a plain space between them read as one bold phrase.",
     doc(), doc(timeline=[P("The deadline for the ", R("first", b=True), " ", R("milestone", b=True), " is Friday 14 March."), P(REVIEW)]),
     expect=['~ format ¶7 "first milestone": bold off → on', "formatting: 1 change"])
case("format-blank-only", "Only the space between two words is made bold: nothing a reader could see.",
     doc(), doc(timeline=[P("The deadline for the first", R(" ", b=True), "milestone is Friday 14 March."), P(REVIEW)]), **NO_DIFF)
case("format-text-and-format-together", "A word replaced and, elsewhere in the paragraph, a word made bold.",
     doc(), doc(timeline=[P("The ", R("deadline", b=True), " for the first milestone is Monday 14 March."), P(REVIEW)]),
     expect=["paragraphs: 1 changed · formatting: 1 change", "~ ¶7: The deadline for the first milestone is [-Friday-]{+Monday+} 14 March.",
             '~ format ¶7 "deadline": bold off → on'])
case("format-new-text-is-not-a-format-change", "Inserted bold text is new text, not reformatted text.",
     doc(), doc(timeline=[P("The ", R("final ", b=True), "deadline for the first milestone is Friday 14 March."), P(REVIEW)]),
     expect=["paragraphs: 1 changed", "{+final +}"], absent=["format"])
case("format-alignment", "A paragraph centred.",
     doc(), doc(timeline=[P(DEADLINE, align="center"), P(REVIEW)]),
     expect=["~ format ¶7: align left → center", "formatting: 1 change"])
case("format-justified", "A paragraph justified (w:jc both).",
     doc(), doc(intro=[P(INTRO, align="both")]), expect=["~ format ¶2: align left → justify"])
case("format-indent", "A paragraph indented with a hanging first line.",
     doc(), doc(timeline=[P(DEADLINE, ind=(720, -360)), P(REVIEW)]),
     expect=["~ format ¶7: indent-left 0pt → 36pt; first-line 0pt → -18pt"])
case("format-spacing", "Space before and after a paragraph changed.",
     doc(), doc(timeline=[P(DEADLINE, space=(240, 0)), P(REVIEW)]),
     expect=["~ format ¶7: space-before 0pt → 12pt; space-after 8pt → 0pt"])
case("format-line-spacing", "A paragraph set to 1.5 line spacing.",
     doc(), doc(timeline=[P(DEADLINE, line=360), P(REVIEW)]),
     expect=["~ format ¶7: line-spacing 1.08× → 1.5×"])
case("format-page-break-before", "\"Page break before\" switched on for a heading.",
     doc(), docx(*[x.replace('<w:pStyle w:val="Heading1"/>', '<w:pStyle w:val="Heading1"/><w:pageBreakBefore/>') if "3 Risks" in x else x for x in plan()]),
     expect=["@@ body › 3 Risks @@", "~ format ¶9: page-break-before off → on"])
case("format-paragraph-style-changed", "A body paragraph turned into a heading: the style change and what it does to the text.",
     note(SCOPE, "Open questions", OUT), note(SCOPE, H("Open questions"), OUT),
     expect=["~ format ¶2: style Normal → heading 1;", "size 11pt → 16pt", "color auto → 2F5496", "formatting: 1 change"])
case("format-heading-level-changed", "A heading demoted from level 1 to level 2.",
     doc(), docx(*[H("3 Risks", level=2) if "3 Risks" in x else x for x in plan()]),
     expect=["~ format ¶9: style heading 1 → heading 2;", "outline-level 1 → 2", "size 16pt → 13pt"])
RED_HEADINGS = styles_xml({"Heading1": dict(rpr='<w:rFonts w:asciiTheme="majorHAnsi" w:hAnsiTheme="majorHAnsi"/><w:b/><w:color w:val="C00000"/><w:sz w:val="36"/>')})
case("format-style-definition-changed", "The Heading 1 style redefined (red, bold, larger): reported once under styles, not on each of the three headings.",
     doc(), doc(styles=RED_HEADINGS),
     expect=["styles: 1 change", "@@ styles @@", "~ style heading 1: size 16pt → 18pt; bold off → on; color 2F5496 → C00000"], absent=["format ¶", "body"])
case("format-style-definition-and-direct-change", "The heading style is redefined and one heading is also underlined by hand: the style once, the heading for its own change only.",
     doc(), docx(*[P(R("2 Timeline", u=True), style="Heading1") if "2 Timeline" in x else x for x in plan()], styles=RED_HEADINGS),
     expect=["styles: 1 change", "formatting: 1 change", "~ format ¶6: underline none → single"], absent=["~ format ¶3", "~ format ¶9", "¶6: size"])
case("format-document-defaults-changed", "The document's default font and size change: one line for the defaults, none for each style that inherits them.",
     doc(), doc(styles=styles_xml(default_rpr='<w:rFonts w:ascii="Georgia" w:hAnsi="Georgia"/><w:sz w:val="24"/>')),
     expect=["@@ styles @@", "~ style (document defaults): font Calibri → Georgia; size 11pt → 12pt", "styles: 1 change"], absent=["style Normal", "style Title", "format ¶"])
case("format-paragraph-spacing-in-style", "Paragraph spacing changed in the Normal style: once, under styles.",
     doc(), doc(styles=styles_xml({"Normal": dict(ppr='<w:spacing w:after="0"/>')})),
     expect=["~ style Normal: space-after 8pt → 0pt", "styles: 1 change"], absent=["format ¶", "List Paragraph"])
STRONG = lambda **kw: doc(timeline=[P("The deadline for the first milestone is ", R("Friday", rstyle="Strong"), " 14 March."), P(REVIEW)], **kw)
case("format-character-style-changed", "The Strong character style gains a colour: once under styles, not on the word that uses it.",
     STRONG(), STRONG(styles=styles_xml({"Strong": dict(rpr='<w:b/><w:color w:val="C00000"/>')})),
     expect=["~ style Strong: color auto → C00000", "styles: 1 change"], absent=["format ¶"])
case("format-character-style-applied", "A word given the Strong character style.",
     doc(), STRONG(), expect=['~ format ¶7 "Friday": bold off → on', "formatting: 1 change"], absent=["styles"])
case("format-character-style-in-bold-paragraph", "The Strong style applied inside a paragraph that is already bold toggles bold off, as it does in Word.",
     note(P(R("Important: read before signing.", b=True))),
     docx('<w:p><w:pPr><w:pStyle w:val="BoldPara"/></w:pPr>' + R("Important: ") + R("read", rstyle="Strong") + R(" before signing.") + "</w:p>",
          styles=styles_xml(add=[("BoldPara", "paragraph", "Bold Paragraph", "Normal", "<w:b/>", "", "")])),
     expect=['"read": bold on → off', "style Normal → Bold Paragraph"])
case("format-unused-style-changed", "A style nothing in the document uses is redefined: not reported.",
     doc(), doc(styles=styles_xml({"Emphasis": dict(rpr='<w:i/><w:color w:val="00B050"/>'), "Heading2": dict(rpr='<w:sz w:val="40"/>')})), **NO_DIFF)
case("format-hyperlink-target-changed", "A hyperlink points somewhere else; its text is the same.",
     note(P("See ", LINK("rIdL1", "the project wiki"), " for details."), links={"rIdL1": "https://wiki.example.com/plan"}),
     note(P("See ", LINK("rIdL1", "the project wiki"), " for details."), links={"rIdL1": "https://wiki.example.com/plan-v2"}),
     expect=['~ format ¶1 "the project wiki": link https://wiki.example.com/plan → https://wiki.example.com/plan-v2'], absent=["paragraphs"])
case("format-hyperlink-added", "Plain text turned into a hyperlink.",
     note("See the project wiki for details."), note(P("See ", LINK("rIdL1", "the project wiki"), " for details."), links={"rIdL1": "https://wiki.example.com/plan"}),
     expect=['~ format ¶1 "the project wiki": underline none → single; color auto → 0563C1; link none → https://wiki.example.com/plan'])
case("format-ignored-with-no-style", "--no-style hides pure formatting changes, direct and by style.",
     doc(), docx(*[P(R(DEADLINE, b=True), align="center") if DEADLINE in x else x for x in plan()], styles=RED_HEADINGS), args=["--no-style"], **NO_DIFF)
case("format-content-only-keeps-text-changes", "--content-only drops formatting and page setup but keeps the text change.",
     doc(), doc(timeline=[P(R(DEADLINE.replace("Friday", "Monday"), b=True)), P(REVIEW)], page=dict(A4, margins=(720, 720, 720, 720))), args=["--content-only"],
     expect=["paragraphs: 1 changed", "[-Friday-]{+Monday+}"], absent=["format", "document", "margins"])
LANDSCAPE = dict(w=16838, h=11906, margins=(1440, 1440, 1440, 1440))
case("format-page-orientation", "The page turned to landscape.",
     doc(), doc(page=LANDSCAPE),
     expect=["page setup: 1 change", "@@ document @@", "~ page size: 21.00×29.70 cm portrait → 29.70×21.00 cm landscape"], absent=["body"])
case("format-page-margins", "Narrower page margins.",
     doc(), doc(page=dict(A4, margins=(720, 720, 720, 720))),
     expect=["~ margins: top 2.54 right 2.54 bottom 2.54 left 2.54 cm → top 1.27 right 1.27 bottom 1.27 left 1.27 cm", "page setup: 1 change"])
case("format-page-setup-ignored-with-no-layout", "--no-layout hides page setup changes.",
     doc(), doc(page=LANDSCAPE), args=["--no-layout"], **NO_DIFF)

# --------------------------------------------------------------------------
# list-: bullets and numbering. Kind and level are compared; labels are not.

STEPS = ["Freeze changes to the billing database.", "Export all customer records.", "Import the records into the new system.",
         "Verify invoice totals against the old system."]


def checklist(items=STEPS, make=BULLET, numbering=None, **kw):
    """A checklist: 1 title, 2 lead-in, then the items, then a closing line."""
    return docx(P("Cut-over checklist", style="Title"), P("Carry out these steps in order."),
                *[make(i) if not i.startswith("<") else i for i in items], P("Report any problem to the project manager."),
                numbering=numbering or numbering_xml(), **kw)


case("list-item-added", "A bullet added in the middle of a list.",
     checklist(), checklist(STEPS[:2] + ["Take a full backup of the new system."] + STEPS[2:]),
     expect=["paragraphs: 1 added", "+ ¶5: • Take a full backup of the new system."], absent=["~", "format"])
case("list-item-removed", "A bullet removed.",
     checklist(), checklist(STEPS[:1] + STEPS[2:]),
     expect=["paragraphs: 1 removed", "- ¶4: • Export all customer records."], absent=["~", "+ ¶"])
case("list-item-edited", "The text of one bullet edited.",
     checklist(), checklist([s.replace("all customer", "all active customer") for s in STEPS]),
     expect=["paragraphs: 1 changed", "~ ¶4: Export all {+active +}customer records."])
case("list-numbered-item-inserted", "An item inserted into a numbered list: every later item gets a new number in Word, but only the new item is a change.",
     checklist(make=NUMBERED), checklist(STEPS[:1] + ["Notify the support desk."] + STEPS[1:], make=NUMBERED),
     expect=["paragraphs: 1 added", "+ ¶4: #. Notify the support desk."], absent=["~", "format"])
case("list-bullets-to-numbers", "A bulleted list turned into a numbered one.",
     checklist(), checklist(make=NUMBERED),
     expect=["formatting: 4 changes", "~ format ¶3: list bullet (level 1) → numbered (level 1)", "~ format ¶6: list bullet (level 1) → numbered (level 1)"],
     absent=["paragraphs"])
case("list-item-demoted", "One bullet indented a level.",
     checklist(), checklist([STEPS[0], BULLET(STEPS[1], level=1), *STEPS[2:]]),
     expect=["formatting: 1 change", "~ format ¶4: list bullet (level 1) → bullet (level 2)"])
case("list-paragraph-becomes-item", "A plain paragraph made into a bullet.",
     checklist([P(STEPS[0]), *STEPS[1:]]), checklist(),
     expect=["~ format ¶3: style Normal → List Paragraph; indent-left 0pt → 36pt; list none → bullet (level 1)", "formatting: 1 change"])
case("list-item-becomes-paragraph", "A bullet turned back into a plain paragraph.",
     checklist(), checklist([*STEPS[:3], P(STEPS[3])]),
     expect=["~ format ¶6: style List Paragraph → Normal; indent-left 36pt → 0pt; list bullet (level 1) → none"])
case("list-nested-items-added", "Two sub-items added under a bullet.",
     checklist(), checklist([STEPS[0], STEPS[1], BULLET("Include archived customers.", level=1), BULLET("Exclude test accounts.", level=1), *STEPS[2:]]),
     expect=["paragraphs: 2 added", "+ ¶5:   • Include archived customers.", "+ ¶6:   • Exclude test accounts."])
case("list-item-moved", "A list item moved to the end of the list.",
     checklist(), checklist([STEPS[1], STEPS[2], STEPS[3], STEPS[0]]),
     expect=["paragraphs: 1 moved", "> ¶6 (moved from ¶3): • Freeze changes to the billing database."], absent=["+ ¶", "- ¶"])
case("list-number-format-not-compared", "A numbered list switched from 1. 2. 3. to a) b) c): labels are not compared, so nothing is reported.",
     checklist(make=NUMBERED), checklist(make=NUMBERED, numbering=numbering_xml({(1, 0): "lowerLetter"})), **NO_DIFF)
case("list-numbering-removed-by-zero", "Numbering switched off on one item the way Word does it, with numId 0.",
     checklist(), checklist([STEPS[0], P(STEPS[1], style="ListParagraph", num=(0, 0)), *STEPS[2:]]),
     expect=["~ format ¶4: list bullet (level 1) → none", "formatting: 1 change"])
LIST_STYLE = [("ListBullet", "paragraph", "List Bullet", "Normal", "", '<w:numPr><w:numId w:val="1"/></w:numPr><w:contextualSpacing/>', ""),
              ("ListNumber", "paragraph", "List Number", "Normal", "", '<w:numPr><w:numId w:val="2"/></w:numPr><w:contextualSpacing/>', "")]
case("list-by-style-changed", "Items that are bullets through their paragraph style (List Bullet) switched to List Number.",
     checklist(make=lambda t: P(t, style="ListBullet"), styles=styles_xml(add=LIST_STYLE)),
     checklist(make=lambda t: P(t, style="ListNumber"), styles=styles_xml(add=LIST_STYLE)),
     expect=["~ format ¶3: style List Bullet → List Number; list bullet (level 1) → numbered (level 1)", "formatting: 4 changes"])
case("list-item-added-and-edited", "One item added and its neighbour edited.",
     checklist(), checklist([STEPS[0], "Announce the maintenance window.", STEPS[1].replace("Export", "Archive"), *STEPS[2:]]),
     expect=["paragraphs: 1 changed, 1 added", "+ ¶4: • Announce the maintenance window.", "~ ¶5: [-Export-]{+Archive+} all customer records."])

# --------------------------------------------------------------------------
# table-: tables are small sheets; cells are addressed R3C2

ROWS = [["Item", "Qty", "Price"], ["Widget", "2", "9.50"], ["Gadget", "1", "20.00"], ["Gizmo", "5", "3.25"]]


def prices(rows=ROWS, before="Prices are valid until the end of the quarter.", after="All prices exclude VAT.", tables=None, **kw):
    """A price list: title, a sentence, the table(s), a sentence."""
    return docx(P("Price list", style="Title"), P(before), *(tables if tables is not None else [TBL(*rows)]), P(after), **kw)


def with_cell(r, c, value, rows=ROWS):
    return [[value if (i, j) == (r, c) else v for j, v in enumerate(row)] for i, row in enumerate(rows)]


case("table-cell-edited", "One cell of a table edited.",
     prices(), prices(with_cell(2, 2, "22.00")),
     expect=["table cells: 1 changed", "~ table 1 R3C3: [-20.00-]{+22.00+}"], absent=["paragraphs", "row", "column"])
case("table-cell-text-edited", "A word changed inside a cell holding a sentence.",
     prices(with_cell(1, 0, "Widget, standard size, boxed")), prices(with_cell(1, 0, "Widget, large size, boxed")),
     expect=["~ table 1 R2C1: Widget, [-standard-]{+large+} size, boxed"])
case("table-cell-filled", "An empty cell gets a value.",
     prices(with_cell(3, 2, "")), prices(), expect=["~ table 1 R4C3: {+3.25+}", "table cells: 1 changed"])
case("table-cell-cleared", "A cell emptied.",
     prices(), prices(with_cell(3, 2, "")), expect=["~ table 1 R4C3: [-3.25-]"])
case("table-row-added", "A row appended to a table.",
     prices(), prices(ROWS + [["Doohickey", "3", "7.00"]]),
     expect=["table rows: +1", "+ table 1 row 5: Doohickey | 3 | 7.00"], absent=["table cells", "~"])
case("table-row-inserted-middle", "A row inserted in the middle: the rows below it are not reported.",
     prices(), prices(ROWS[:2] + [["Doohickey", "3", "7.00"]] + ROWS[2:]),
     expect=["table rows: +1", "+ table 1 row 3: Doohickey | 3 | 7.00"], absent=["~", "Gadget", "Gizmo"])
case("table-row-removed", "A row deleted.",
     prices(), prices(ROWS[:2] + ROWS[3:]),
     expect=["table rows: -1", "- table 1 row 3: Gadget | 1 | 20.00"], absent=["~", "+ table"])
case("table-row-added-and-cell-edited", "A row inserted and, below it, a cell edited: the edited cell gets its new address.",
     prices(), prices(ROWS[:1] + [["Doohickey", "3", "7.00"]] + with_cell(3, 1, "6")[1:]),
     expect=["table cells: 1 changed · table rows: +1", "+ table 1 row 2: Doohickey | 3 | 7.00", "~ table 1 R5C2: [-5-]{+6+}"])
case("table-rows-reordered", "A row moved to the bottom of its table: removed where it was, added where it is.",
     prices(), prices([ROWS[0], ROWS[2], ROWS[3], ROWS[1]]),
     expect=["table rows: +1 -1", "- table 1 row 2: Widget | 2 | 9.50", "+ table 1 row 4: Widget | 2 | 9.50"], absent=["~"])
case("table-column-added", "A column inserted between two others: one line for the column, none for the cells that shifted.",
     prices(), prices([[r[0], s, *r[1:]] for r, s in zip(ROWS, ["SKU", "W-1", "G-2", "Z-3"])]),
     expect=["table columns: +1", "+ table 1 column 2: SKU | W-1 | G-2 | Z-3"], absent=["~", "table rows", "table cells"])
case("table-column-removed", "A column deleted.",
     prices(), prices([[r[0], r[2]] for r in ROWS]),
     expect=["table columns: -1", "- table 1 column 2: Qty | 2 | 1 | 5"], absent=["~"])
case("table-row-and-column-added", "A row and a column added at once.",
     prices(), prices([[*r, t] for r, t in zip(ROWS + [["Doohickey", "3", "7.00"]], ["Total", "19.00", "20.00", "16.25", "21.00"])]),
     expect=["table rows: +1 · table columns: +1", "+ table 1 column 4: Total | 19.00 | 20.00 | 16.25 | 21.00", "+ table 1 row 5: Doohickey | 3 | 7.00 | 21.00"])
case("table-header-renamed", "A column heading renamed.",
     prices(), prices(with_cell(0, 2, "Unit price")),
     expect=["~ table 1 R1C3: [-Price-]{+Unit price+}", "table cells: 1 changed"], absent=["column"])
case("table-added", "A table added to the document.",
     prices(tables=[]), prices(),
     expect=["tables: 1 added", "+ table 1: 4 rows × 3 columns", "    Item | Qty | Price", "    Gizmo | 5 | 3.25"], absent=["table rows", "paragraphs"])
case("table-removed", "A table deleted from the document.",
     prices(), prices(tables=[]),
     expect=["tables: 1 removed", "- table 1: 4 rows × 3 columns", "    Widget | 2 | 9.50"], absent=["table rows"])
STOCK = [["Warehouse", "Stock"], ["Rotterdam", "140"], ["Leeds", "75"]]
case("table-second-table-edited", "Two tables; a cell of the second one edited.",
     prices(tables=[TBL(*ROWS), P("Stock levels at the end of the month:"), TBL(*STOCK)]),
     prices(tables=[TBL(*ROWS), P("Stock levels at the end of the month:"), TBL(*with_cell(2, 1, "90", STOCK))]),
     expect=["~ table 2 R3C2: [-75-]{+90+}"], absent=["table 1"])
case("table-moved", "A table and the paragraph after it trade places: one of the two is reported as moved, nothing as changed.",
     prices(tables=[TBL(*ROWS), P("Stock levels at the end of the month:"), TBL(*STOCK), P("Stock is counted on the last working day.")]),
     prices(tables=[TBL(*ROWS), P("Stock levels at the end of the month:"), P("Stock is counted on the last working day."), TBL(*STOCK)]),
     expect=["tables: 1 moved", "> table 2 (moved from table 2): 3 rows × 2 columns"], absent=["table cells", "table rows", "+ table", "- table", "+ ¶", "- ¶"])
case("table-cell-with-two-paragraphs", "A cell holding two paragraphs; the second one edited.",
     prices([ROWS[0], [TC("Widget", "Sold in boxes of ten."), "2", "9.50"], *ROWS[2:]]),
     prices([ROWS[0], [TC("Widget", "Sold in boxes of twelve."), "2", "9.50"], *ROWS[2:]]),
     expect=["~ table 1 R2C1: Widget\\nSold in boxes of [-ten-]{+twelve+}."])
case("table-cell-formatting", "A header cell made bold: a formatting change addressed by cell.",
     prices(), prices([[TC(P(R("Item", b=True))), "Qty", "Price"], *ROWS[1:]]),
     expect=["formatting: 1 change", "~ format table 1 R1C1: bold off → on"], absent=["table cells"])
case("table-cell-word-formatting", "One word in a cell made italic.",
     prices(with_cell(1, 0, "Widget, standard size")), prices([ROWS[0], [TC(P("Widget, ", R("standard", i=True), " size")), "2", "9.50"], *ROWS[2:]]),
     expect=['~ format table 1 R2C1 "standard": italic off → on'])
SPAN_OLD = TBL(["Item", "Qty", "Price"], ["Widget", "2", "9.50"], [TC("Total", span=2), "19.00"])
SPAN_NEW = TBL(["Item", "Qty", "Price"], ["Widget", "2", "9.50"], [TC("Total", span=2), "21.00"])
case("table-merged-cells", "A row whose first cell spans two columns: the cell after it is still in column 3.",
     prices(tables=[SPAN_OLD]), prices(tables=[SPAN_NEW]),
     expect=["~ table 1 R3C3: [-19.00-]{+21.00+}", "table cells: 1 changed"])
case("table-cells-merged", "Two cells of a row, one of them empty, merged into one that spans both columns: the text is where it was, and merges as such are not compared.",
     prices(tables=[TBL(["Item", "Qty", "Price"], ["Widget", "2", "9.50"], ["Total", "", "19.00"])]), prices(tables=[SPAN_OLD]), **NO_DIFF)
NESTED = lambda qty: TBL(["Bundle", "Contents"], ["Starter", TC(P("Includes:"), TBL(["Widget", qty], ["Gadget", "1"]), P())])
case("table-nested-table-edited", "A table inside a cell: its rows read as lines of the cell.",
     prices(tables=[NESTED("2")]), prices(tables=[NESTED("4")]),
     expect=["~ table 1 R2C2: Includes:\\nWidget | [-2-]{+4+}\\nGadget | 1", "table cells: 1 changed"])
case("table-and-paragraph-edited", "A paragraph and a table cell edited in the same document.",
     prices(), prices(with_cell(1, 1, "4"), after="All prices exclude VAT and shipping."),
     expect=["paragraphs: 1 changed · table cells: 1 changed", "~ table 1 R2C2: [-2-]{+4+}", "~ ¶3: All prices exclude VAT{+ and shipping+}."])
case("table-under-heading", "A table edit is listed under the heading the table sits below.",
     docx(*plan(risks=[P(RISK), TBL(*STOCK), P(BUDGET)])), docx(*plan(risks=[P(RISK), TBL(*with_cell(1, 1, "150", STOCK)), P(BUDGET)])),
     expect=["@@ body › 3 Risks @@", "~ table 1 R2C2: [-140-]{+150+}"])
BIG = [["Ref", "Description", "Owner"]] + [[f"R-{n:03}", f"Requirement number {n}", f"Team {n % 4}"] for n in range(1, 61)]
case("table-large-one-row-edited", "A sixty-row table with one cell edited and one row removed.",
     prices(BIG), prices([r if r[0] != "R-041" else [r[0], r[1], "Team 9"] for r in BIG if r[0] != "R-017"]),
     expect=["table cells: 1 changed · table rows: -1", "- table 1 row 18: R-017 | Requirement number 17 | Team 1", "~ table 1 R41C3: Team [-1-]{+9+}"])

# --------------------------------------------------------------------------
# image-: pictures are compared by content (SHA-256), size, alt text and placement

RED, BLUE, GREEN = png((200, 30, 30)), png((30, 60, 200)), png((30, 160, 60), 16, 16)


def brand(*pictures, media=None, **kw):
    """A brand guide: 1 title, 2 a sentence, then one paragraph per picture, then a closing sentence."""
    return docx(P("Brand guide", style="Title"), P("The logo must appear on every page."), *[P(p) for p in pictures],
                P("Do not stretch or recolour the logo."), media=media if media is not None else {"rIdI1": ("image1.png", RED)}, **kw)


LOGO = IMG("rIdI1", alt="Company logo")
case("image-added", "A picture added.",
     brand(media={}), brand(LOGO),
     expect=["images: 1 added", f'+ image 1: "Company logo" png {len(RED)} bytes sha256:', "4.00×3.00 cm, inline"], absent=["paragraphs"])
case("image-removed", "A picture deleted.",
     brand(LOGO), brand(media={}), expect=["images: 1 removed", '- image 1: "Company logo" png'], absent=["paragraphs"])
case("image-replaced", "The picture file replaced by another of the same size on the page: only the content differs.",
     brand(LOGO), brand(LOGO, media={"rIdI1": ("image1.png", BLUE)}),
     expect=["images: 1 changed", f'~ image 1 "Company logo": content png {len(RED)} bytes sha256:', f" → png {len(BLUE)} bytes sha256:"], absent=["size", "alt", "placement"])
case("image-resized", "A picture resized on the page; the file is the same.",
     brand(LOGO), brand(IMG("rIdI1", alt="Company logo", cm=(6, 4.5))),
     expect=['~ image 1 "Company logo": size 4.00×3.00 cm → 6.00×4.50 cm', "images: 1 changed"], absent=["content"])
case("image-alt-text-changed", "The alternative text of a picture rewritten.",
     brand(LOGO), brand(IMG("rIdI1", alt="Company logo, blue on white")),
     expect=['~ image 1 "Company logo, blue on white": alt "Company logo" → "Company logo, blue on white"'], absent=["content", "size"])
case("image-alt-text-added", "A picture without alternative text gets one.",
     brand(IMG("rIdI1")), brand(LOGO), expect=['alt "" → "Company logo"', "images: 1 changed"])
case("image-inline-to-floating", "An inline picture made to float with square text wrapping.",
     brand(LOGO), brand(IMG("rIdI1", alt="Company logo", floating=("wrapSquare", 2, 1))),
     expect=['~ image 1 "Company logo": placement inline → floating, square wrap, at 2.00 cm from column / 1.00 cm from paragraph'])
case("image-floating-moved", "A floating picture dragged three centimetres to the right.",
     brand(IMG("rIdI1", alt="Company logo", floating=("wrapSquare", 2, 1))), brand(IMG("rIdI1", alt="Company logo", floating=("wrapSquare", 5, 1))),
     expect=["placement floating, square wrap, at 2.00 cm from column / 1.00 cm from paragraph → floating, square wrap, at 5.00 cm from column / 1.00 cm from paragraph"])
case("image-wrap-changed", "A floating picture sent behind the text.",
     brand(IMG("rIdI1", alt="Company logo", floating=("wrapSquare", 2, 1))), brand(IMG("rIdI1", alt="Company logo", floating=("behind", 2, 1))),
     expect=["placement floating, square wrap,", "→ floating, behind text,"])
TWO = {"rIdI1": ("image1.png", RED), "rIdI2": ("image2.png", BLUE)}
case("image-second-of-two-replaced", "Two pictures; the second one replaced.",
     brand(LOGO, IMG("rIdI2", alt="Partner logo", pic_id=2), media=TWO),
     brand(LOGO, IMG("rIdI2", alt="Partner logo", pic_id=2), media=dict(TWO, rIdI2=("image2.png", GREEN))),
     expect=['~ image 2 "Partner logo": content png'], absent=["image 1"])
case("image-inserted-before-another", "A picture inserted above an existing one: one addition, and the old picture is not reported.",
     brand(LOGO), brand(IMG("rIdI2", alt="Partner logo", pic_id=2), LOGO, media=TWO),
     expect=["images: 1 added", '+ image 1: "Partner logo" png'], absent=["~ image", "Company logo"])
case("image-replaced-and-resized", "A picture replaced by a different file and resized.",
     brand(LOGO), brand(IMG("rIdI1", alt="Company logo", cm=(5, 5)), media={"rIdI1": ("image1.png", GREEN)}),
     expect=["content png", "; size 4.00×3.00 cm → 5.00×5.00 cm", "images: 1 changed"])
case("image-in-text-paragraph", "A picture sitting in a paragraph of text is replaced; the text is untouched.",
     docx(P("Our logo: ", LOGO, " (use on white only)."), media={"rIdI1": ("image1.png", RED)}),
     docx(P("Our logo: ", LOGO, " (use on white only)."), media={"rIdI1": ("image1.png", BLUE)}),
     expect=["images: 1 changed", '~ image 1 "Company logo": content'], absent=["paragraphs"])
case("image-in-table-cell", "A picture inside a table cell is replaced: it shows as a change to the cell.",
     prices([ROWS[0], [TC(P("Widget"), P(LOGO)), "2", "9.50"]], media={"rIdI1": ("image1.png", RED)}),
     prices([ROWS[0], [TC(P("Widget"), P(LOGO)), "2", "9.50"]], media={"rIdI1": ("image1.png", BLUE)}),
     expect=["table cells: 1 changed", "~ table 1 R2C1: Widget\\n[image: \"Company logo\" png"])
VML = lambda rid: R(raw=f'<w:pict><v:shape id="logo" type="#_x0000_t75" alt="Company logo" style="width:113.4pt;height:85.05pt"><v:imagedata r:id="{rid}" o:title="logo"/></v:shape></w:pict>')
case("image-legacy-vml-replaced", "A picture stored the old way (VML, as files converted from .doc have them) is replaced.",
     brand(VML("rIdI1")), brand(VML("rIdI1"), media={"rIdI1": ("image1.png", BLUE)}),
     expect=['~ image 1 "Company logo": content png', "images: 1 changed"], absent=["size"])
LINKED = lambda url: docx(P(R(raw=IMG("rIdX", alt="Chart")[5:-6].replace('r:embed="rIdX"', 'r:link="rIdX"'))),
                          raw_parts={}, post=lambda parts: {k: (v.replace("</Relationships>", f'<Relationship Id="rIdX" Type="{REL}/image" Target="{url}" TargetMode="External"/></Relationships>')
                                                                  if k == "word/_rels/document.xml.rels" else v) for k, v in parts.items()})
case("image-linked-target-changed", "A linked (not embedded) picture points at another file.",
     LINKED("https://example.com/chart-q1.png"), LINKED("https://example.com/chart-q2.png"),
     expect=['~ image 1 "Chart": content linked https://example.com/chart-q1.png → linked https://example.com/chart-q2.png'])

# --------------------------------------------------------------------------
# header-: headers and footers are stories of their own

HEAD = lambda text="Acme Ltd — Migration Plan — draft 2": {"default": [P(text, style="Header")]}
FOOT = lambda text="Confidential": {"default": [P(text, style="Footer")]}
PAGE_FOOTER = lambda cached: {"default": [P(R("Page "), FIELD("PAGE", cached), R(" of "), FIELD("NUMPAGES", "9" if cached != "1" else "4"), style="Footer")]}

case("header-text-edited", "The page header reworded.",
     doc(headers=HEAD()), doc(headers=HEAD("Acme Ltd — Migration Plan — final")),
     expect=["paragraphs: 1 changed", "@@ header @@", "~ ¶1: Acme Ltd — Migration Plan — [-draft 2-]{+final+}"], absent=["body"])
case("header-added", "A document without a header gets one.",
     doc(), doc(headers=HEAD()),
     expect=["@@ header (added) @@", "+ ¶1: Acme Ltd — Migration Plan — draft 2", "paragraphs: 1 added"], absent=["body"])
case("header-removed", "The header deleted.",
     doc(headers=HEAD()), doc(), expect=["@@ header (removed) @@", "- ¶1: Acme Ltd — Migration Plan — draft 2"])
case("header-emptied", "The header's text deleted, leaving the empty paragraph Word keeps: the same as no header.",
     doc(headers=HEAD()), doc(headers={"default": [P(style="Header")]}), expect=["@@ header (removed) @@", "paragraphs: 1 removed"])
case("header-footer-replaced", "The one-word footer replaced by other words: nothing in common, so a removal and an addition. The header is untouched.",
     doc(headers=HEAD(), footers=FOOT()), doc(headers=HEAD(), footers=FOOT("Internal use only")),
     expect=["@@ footer @@", "- ¶1: Confidential", "+ ¶1: Internal use only"], absent=["@@ header", "body"])
case("header-and-body-edited", "One edit in the body, one in the header: the body comes first.",
     doc(headers=HEAD()), doc(headers=HEAD("Acme Ltd — Migration Plan — draft 3"), timeline=timeline(DEADLINE.replace("Friday", "Monday"))),
     expect=["paragraphs: 2 changed", "@@ body › 2 Timeline @@\n~ ¶7:", "@@ header @@\n~ ¶1: Acme Ltd — Migration Plan — draft [-2-]{+3+}"])
case("header-formatting", "The header made bold.",
     doc(headers=HEAD()), doc(headers={"default": [P(R("Acme Ltd — Migration Plan — draft 2", b=True), style="Header")]}),
     expect=["@@ header @@", "~ format ¶1: bold off → on"])
FIRST = lambda text: dict(headers={"default": [P("Migration Plan", style="Header")], "first": [P(text, style="Header")]})
case("header-first-page-edited", "A different first-page header, edited.",
     doc(title_page=True, **FIRST("Acme Ltd — Project Office")), doc(title_page=True, **FIRST("Acme Ltd — Programme Office")),
     expect=["@@ first-page header @@", "[-Project-]{+Programme+} Office"], absent=["@@ header @@"])
case("header-first-page-switched-on", "\"Different first page\" switched on: the first-page header, already in the file, starts to show.",
     doc(**FIRST("Acme Ltd — Project Office")), doc(title_page=True, **FIRST("Acme Ltd — Project Office")),
     expect=["@@ first-page header (added) @@", "+ ¶1: Acme Ltd — Project Office"])
case("header-unused-first-page-ignored", "A first-page header that is in the file but switched off is edited: nobody sees it, nothing is reported.",
     doc(**FIRST("Acme Ltd — Project Office")), doc(**FIRST("Something else entirely")), **NO_DIFF)
EVEN = lambda text: dict(headers={"default": [P("Migration Plan", style="Header")], "even": [P(text, style="Header")]}, even_pages=True)
case("header-even-page-edited", "Odd and even pages have different headers; the even one is edited.",
     doc(**EVEN("Acme Ltd")), doc(**EVEN("Acme Holdings Ltd")),
     expect=["@@ even-page header @@", "~ ¶1: Acme {+Holdings +}Ltd"])
case("header-table-cell-edited", "A header laid out as a table: one cell edited.",
     doc(headers={"default": [TBL(["Acme Ltd", "Migration Plan", "v1"]), P(style="Header")]}),
     doc(headers={"default": [TBL(["Acme Ltd", "Migration Plan", "v2"]), P(style="Header")]}),
     expect=["@@ header @@", "~ table 1 R1C3: [-v1-]{+v2+}"])
case("header-image-replaced", "The logo in the header is replaced.",
     doc(extra_story={"rIdH9": ("header9.xml", "hdr", [P(LOGO, style="Header")], {"rIdI1": ("logo.png", RED)})}, sect_refs='<w:headerReference w:type="default" r:id="rIdH9"/>'),
     doc(extra_story={"rIdH9": ("header9.xml", "hdr", [P(LOGO, style="Header")], {"rIdI1": ("logo.png", BLUE)})}, sect_refs='<w:headerReference w:type="default" r:id="rIdH9"/>'),
     expect=["@@ header @@", '~ image 1 "Company logo": content png', "images: 1 changed"])
SECOND = lambda text: docx(
    P("Part one of the report."), P(SCOPE, extra=sect_pr('<w:headerReference w:type="default" r:id="rIdHa"/>')), P("Part two of the report."), P(OUT),
    sect_refs='<w:headerReference w:type="default" r:id="rIdHb"/>',
    extra_story={"rIdHa": ("header1.xml", "hdr", [P("Part one", style="Header")], {}), "rIdHb": ("header2.xml", "hdr", [P(text, style="Header")], {})})
case("header-second-section-edited", "Two sections with their own headers; the second section's header is edited.",
     SECOND("Part two"), SECOND("Part two — appendix"),
     expect=["@@ header (section 2) @@", "~ ¶1: Part two{+ — appendix+}"], absent=["@@ header @@"])

# --------------------------------------------------------------------------
# note-: footnotes and endnotes

NOTED = lambda *notes, kind="footnote": dict(
    timeline=[P(DEADLINE, *([FN(2, kind)] if len(notes) > 0 else [])), P(REVIEW, *([FN(3, kind)] if len(notes) > 1 else []))],
    **{kind + "s": {n + 2: text for n, text in enumerate(notes)}})
case("note-footnote-added", "A footnote added: its mark appears in the sentence, its text under footnotes.",
     doc(footnotes={}), doc(**NOTED("Subject to approval by the board.")),
     expect=["paragraphs: 1 changed, 1 added", "~ ¶7: …for the first milestone is Friday 14 March.{+[footnote]+}",
             "@@ footnotes (added) @@", "+ ¶1: Subject to approval by the board."])
case("note-footnote-removed", "A footnote deleted.",
     doc(**NOTED("Subject to approval by the board.")), doc(footnotes={}),
     expect=["14 March.[-[footnote]-]", "@@ footnotes (removed) @@", "- ¶1: Subject to approval by the board."])
case("note-footnote-edited", "The text of a footnote edited; the body is untouched.",
     doc(**NOTED("Subject to approval by the board.")), doc(**NOTED("Subject to approval by the steering committee.")),
     expect=["paragraphs: 1 changed", "@@ footnotes @@", "~ ¶1: Subject to approval by the [-board-]{+steering committee+}."], absent=["body"])
case("note-second-footnote-added", "A second footnote added after the first.",
     doc(**NOTED("Subject to approval by the board.")), doc(**NOTED("Subject to approval by the board.", "Meetings are held on Tuesdays.")),
     expect=["@@ footnotes @@", "+ ¶2: Meetings are held on Tuesdays.", "steering committee.{+[footnote]+}"], absent=["~ ¶1: Subject"])
case("note-footnote-inserted-before-another", "A footnote inserted earlier in the text than the existing one: Word renumbers, the diff shows one new note.",
     doc(scope=[P(SCOPE), P(OUT)], timeline=[P(DEADLINE), P(REVIEW, FN(2))], footnotes={2: "Meetings are held on Tuesdays."}),
     doc(scope=[P(SCOPE, FN(3)), P(OUT)], timeline=[P(DEADLINE), P(REVIEW, FN(2))], footnotes={2: "Meetings are held on Tuesdays.", 3: "The partner portal is excluded."}),
     expect=["@@ footnotes @@", "+ ¶1: The partner portal is excluded.", "paragraphs: 1 changed, 1 added"], absent=["Tuesdays"])
case("note-footnote-formatting", "A word in a footnote made italic.",
     doc(**NOTED("Subject to approval by the board.")),
     doc(timeline=[P(DEADLINE, FN(2)), P(REVIEW)], footnotes={2: [R("Subject to ") + R("approval", i=True) + R(" by the board.")]}),
     expect=["@@ footnotes @@", '~ format ¶1 "approval": italic off → on'])
case("note-footnote-with-two-paragraphs", "A footnote of two paragraphs; the second is edited.",
     doc(timeline=[P(DEADLINE, FN(2)), P(REVIEW)], footnotes={2: ["Subject to approval by the board.", "See the minutes of the January meeting."]}),
     doc(timeline=[P(DEADLINE, FN(2)), P(REVIEW)], footnotes={2: ["Subject to approval by the board.", "See the minutes of the February meeting."]}),
     expect=["@@ footnotes @@", "~ ¶2: See the minutes of the [-January-]{+February+} meeting."])
case("note-endnote-edited", "The text of an endnote edited.",
     doc(**NOTED("Source: annual report 2019.", kind="endnote")), doc(**NOTED("Source: annual report 2020.", kind="endnote")),
     expect=["@@ endnotes @@", "~ ¶1: Source: annual report [-2019-]{+2020+}."])
case("note-footnote-becomes-endnote", "A footnote converted to an endnote.",
     doc(**NOTED("Subject to approval by the board.")), doc(**NOTED("Subject to approval by the board.", kind="endnote")),
     expect=["14 March.[[-footnote-]{+endnote+}]", "@@ footnotes (removed) @@", "@@ endnotes (added) @@"])

# --------------------------------------------------------------------------
# comment-: review comments, titled by author and the text they are attached to

COMMENTED = lambda *comments, text="Friday 14 March": dict(
    timeline=[P("The deadline for the first milestone is ", CMT(0, text) if comments else text, "."), P(REVIEW)],
    comments={n: c for n, c in enumerate(comments)})
ASK = ("Dana Reviewer", "Is this date confirmed?")
case("comment-added", "A reviewer comments on a phrase: the comment is new, the text it is attached to is not changed.",
     doc(comments={}), doc(**COMMENTED(ASK)),
     expect=["paragraphs: 1 added", '@@ comments (added) › Dana Reviewer on "Friday 14 March" @@', "+ ¶1: Is this date confirmed?"], absent=["body", "~ ¶"])
case("comment-removed", "A comment deleted (or resolved and removed).",
     doc(**COMMENTED(ASK)), doc(comments={}),
     expect=['@@ comments (removed) › Dana Reviewer on "Friday 14 March" @@', "- ¶1: Is this date confirmed?"], absent=["body"])
case("comment-edited", "The text of a comment edited.",
     doc(**COMMENTED(ASK)), doc(**COMMENTED(("Dana Reviewer", "Is this date confirmed by the client?"))),
     expect=['@@ comments › Dana Reviewer on "Friday 14 March" @@', "~ ¶1: Is this date confirmed{+ by the client+}?"])
case("comment-second-author-replies", "A second person adds a comment on the same phrase.",
     doc(**COMMENTED(ASK)),
     doc(timeline=[P("The deadline for the first milestone is ", '<w:commentRangeStart w:id="0"/><w:commentRangeStart w:id="1"/>', R("Friday 14 March"),
                     '<w:commentRangeEnd w:id="0"/>', R(raw='<w:commentReference w:id="0"/>'), '<w:commentRangeEnd w:id="1"/>',
                     R(raw='<w:commentReference w:id="1"/>'), "."), P(REVIEW)],
         comments={0: ASK, 1: ("Sam Planner", "Yes, the client signed off on Tuesday.")}),
     expect=['@@ comments › Sam Planner on "Friday 14 March" @@', "+ ¶2: Yes, the client signed off on Tuesday.", "paragraphs: 1 added"], absent=["Is this date"])
case("comment-without-range", "A comment that marks a point rather than a phrase is titled by its author alone.",
     doc(comments={}), doc(timeline=[P(DEADLINE, R(raw='<w:commentReference w:id="0"/>')), P(REVIEW)], comments={0: ASK}),
     expect=["@@ comments (added) › Dana Reviewer @@", "+ ¶1: Is this date confirmed?"], absent=[" on "])
case("comment-commented-text-edited", "The phrase a comment is attached to is edited; the comment itself is not.",
     doc(**COMMENTED(ASK)), doc(**COMMENTED(ASK, text="Monday 17 March")),
     expect=["paragraphs: 1 changed", "@@ body › 2 Timeline @@", "[-Friday 14-]{+Monday 17+} March"], absent=["comments"])
case("comment-with-two-paragraphs", "A comment of two paragraphs gains a third.",
     doc(**COMMENTED(("Dana Reviewer", ["Is this date confirmed?", "The client mentioned a delay."]))),
     doc(**COMMENTED(("Dana Reviewer", ["Is this date confirmed?", "The client mentioned a delay.", "Please check before Thursday."]))),
     expect=["+ ¶3: Please check before Thursday.", "paragraphs: 1 added"])

# --------------------------------------------------------------------------
# tracked-: tracked changes are read as if accepted; the summary counts what is pending

TRACKED_WORD = P("The deadline for the first milestone is ", DEL("Friday"), INS("Monday"), " 14 March.")
case("tracked-replacement-pending-vs-accepted", "A tracked replacement, then the same document with it accepted: no difference, and the summary says what was pending.",
     doc(timeline=[TRACKED_WORD, P(REVIEW)]), doc(timeline=timeline(DEADLINE.replace("Friday", "Monday"))),
     expect=["no differences · tracked changes pending: 2 (1 insertion, 1 deletion) → 0"], absent=["@@"])
case("tracked-replacement-vs-original", "The original, then the same document with a tracked replacement: shown as the change it will be once accepted.",
     doc(), doc(timeline=[TRACKED_WORD, P(REVIEW)]),
     expect=["paragraphs: 1 changed · tracked changes pending: 0 → 2 (1 insertion, 1 deletion)", "~ ¶7: The deadline for the first milestone is [-Friday-]{+Monday+} 14 March."])
case("tracked-insertion-pending", "A tracked insertion against the original.",
     doc(), doc(scope=[P("The project covers the billing system", INS(", the data warehouse"), " and the customer portal."), P(OUT)]),
     expect=["tracked changes pending: 0 → 1 (1 insertion)", "billing system{+, the data warehouse+} and the customer portal."])
case("tracked-deletion-pending", "A tracked deletion against the original: the deleted words are gone.",
     doc(), doc(risks=[P("The ", DEL("main "), "risk is a delay in the delivery of the new servers."), P(BUDGET)]),
     expect=["tracked changes pending: 0 → 1 (1 deletion)", "~ ¶10: The [-main -]risk is a delay"])
case("tracked-same-changes-pending-on-both-sides", "Both versions carry the same pending change and differ elsewhere.",
     doc(timeline=[TRACKED_WORD, P(REVIEW)]), doc(timeline=[TRACKED_WORD, P(REVIEW.replace("two", "three"))]),
     expect=["paragraphs: 1 changed · tracked changes pending: 2 (1 insertion, 1 deletion)", "~ ¶8: Progress is reviewed every [-two-]{+three+} weeks"], absent=["¶7"])
case("tracked-paragraph-inserted", "A whole paragraph inserted with tracking on (its paragraph mark is tracked too).",
     doc(), doc(scope=[P(SCOPE), "<w:p><w:pPr><w:rPr>" + '<w:ins w:id="5" w:author="Dana Reviewer" w:date="2020-01-01T00:00:00Z"/>' + "</w:rPr></w:pPr>" + INS(TEAM, rev=6) + "</w:p>", P(OUT)]),
     expect=["paragraphs: 1 added · tracked changes pending: 0 → 2 (2 insertions)", "+ ¶5: " + TEAM])
JOINED = ("<w:p><w:pPr><w:rPr>" + '<w:del w:id="7" w:author="Dana Reviewer" w:date="2020-01-01T00:00:00Z"/>' + "</w:rPr></w:pPr>" + R("The deadline is Friday.") + "</w:p>"
          + P(" The review follows on Monday."))
case("tracked-paragraph-mark-deleted", "A tracked deletion of a paragraph mark joins two paragraphs: read as the one paragraph it will be.",
     note("Schedule", "The deadline is Friday. The review follows on Monday."), docx(P("Schedule"), JOINED),
     expect=["no differences · tracked changes pending: 0 → 1 (1 deletion)"], absent=["@@"])
REV = 'w:author="Dana Reviewer" w:date="2020-01-01T00:00:00Z"'
MOVED = lambda: [P(INTRO), f'<w:p><w:pPr><w:rPr><w:moveFrom w:id="8" {REV}/></w:rPr></w:pPr><w:moveFrom w:id="9" {REV}>{R(SCOPE)}</w:moveFrom></w:p>', P(OUT),
                 f'<w:p><w:pPr><w:rPr><w:moveTo w:id="10" {REV}/></w:rPr></w:pPr><w:moveTo w:id="11" {REV}>{R(SCOPE)}</w:moveTo></w:p>']
case("tracked-move-pending-vs-done", "A paragraph moved with tracking on, then the document with the paragraph simply moved: the same text in the same order.",
     docx(*MOVED()), note(INTRO, OUT, SCOPE),
     expect=["no differences · tracked changes pending: 1 (1 move) → 0"], absent=["@@"])
case("tracked-move-vs-original", "The original, then a paragraph moved with tracking on: shown as the move it will be.",
     note(INTRO, SCOPE, OUT), docx(*MOVED()),
     expect=["paragraphs: 1 moved · tracked changes pending: 0 → 1 (1 move)", "> ¶3 (moved from ¶2): " + SCOPE], absent=["+ ¶", "- ¶"])
case("tracked-formatting-change", "A tracked formatting change (bold): the new formatting is what counts.",
     doc(), doc(timeline=[P("The deadline for the first milestone is ", R("Friday", b=True, extra='<w:rPrChange w:id="3" w:author="Dana Reviewer" w:date="2020-01-01T00:00:00Z"><w:rPr/></w:rPrChange>'), " 14 March."), P(REVIEW)]),
     expect=['~ format ¶7 "Friday": bold off → on', "formatting: 1 change · tracked changes pending: 0 → 1 (1 formatting change)"])
ROW_DEL = TR("Gadget", "1", "20.00", pr='<w:del w:id="4" w:author="Dana Reviewer" w:date="2020-01-01T00:00:00Z"/>')
case("tracked-table-row-deleted", "A table row deleted with tracking on: read as gone.",
     prices(), prices([ROWS[0], ROWS[1], ROW_DEL, ROWS[3]]),
     expect=["table rows: -1 · tracked changes pending: 0 → 1 (1 deletion)", "- table 1 row 3: Gadget | 1 | 20.00"])
ROW_INS = TR("Doohickey", "3", "7.00", pr='<w:ins w:id="4" w:author="Dana Reviewer" w:date="2020-01-01T00:00:00Z"/>')
case("tracked-table-row-inserted", "A table row inserted with tracking on.",
     prices(), prices([*ROWS, ROW_INS]),
     expect=["table rows: +1 · tracked changes pending: 0 → 1 (1 insertion)", "+ table 1 row 5: Doohickey | 3 | 7.00"])
case("tracked-rejected", "A pending insertion, then the document with it rejected: the inserted words go.",
     doc(scope=[P("The project covers the billing system", INS(", the data warehouse"), " and the customer portal."), P(OUT)]), doc(),
     expect=["paragraphs: 1 changed · tracked changes pending: 1 (1 insertion) → 0", "billing system[-, the data warehouse-] and the customer portal."])

# --------------------------------------------------------------------------
# reader-: the same document saved differently must show no differences


def rich(body=None, **kw):
    """A document with a bit of everything: styles, a list, a link, a table, a picture, a footnote, header and footer."""
    body = body or [
        P("Migration Plan", style="Title"), P("The deadline for the first milestone is ", R("Friday", b=True), " 14 March.", FN(2)),
        H("1 Scope"), BULLET("Billing system"), BULLET("Customer portal"), P("See ", LINK("rIdL1", "the project wiki"), " for details."),
        TBL(*ROWS), P(LOGO), P(REVIEW)]
    args = dict(numbering=numbering_xml(), footnotes={2: "Subject to approval by the board."}, links={"rIdL1": "https://wiki.example.com/plan"},
                media={"rIdI1": ("image1.png", RED)}, headers=HEAD(), footers=PAGE_FOOTER("1"))
    args.update(kw)
    return docx(*body, **args)


def other_prefix(x):
    return x.replace("<w:", "<ns0:").replace("</w:", "</ns0:").replace(" w:", " ns0:").replace("xmlns:w=", "xmlns:ns0=")


def default_namespace(x):
    return x.replace("<w:", "<").replace("</w:", "</").replace(f'xmlns:w="{W}"', f'xmlns="{W}" xmlns:w="{W}"')


def strict(parts):
    """The package as a Strict Open XML document: other namespace names, lengths with units."""
    swap = lambda x: re.sub(r"http://schemas\.openxmlformats\.org/(wordprocessingml|officeDocument|drawingml)/2006/", r"http://purl.oclc.org/ooxml/\1/", x)
    out = {}
    for name, body in parts.items():
        if isinstance(body, str) and name != "[Content_Types].xml" and "docProps" not in name:
            body = swap(body).replace('w:w="11906" w:h="16838"', 'w:w="595.3pt" w:h="841.9pt"').replace('<w:sz w:val="22"/>', '<w:sz w:val="11pt"/>')
            body = body.replace('w:after="160"', 'w:after="8pt"')
        out[name] = body
    return out


def with_rsids(x):
    return (x.replace("<w:p>", '<w:p w:rsidR="00A1B2C3" w:rsidRDefault="00D4E5F6" w:rsidP="00112233">').replace("<w:r>", '<w:r w:rsidRPr="00445566">')
            .replace("<w:tr>", '<w:tr w:rsidR="00778899">'))


SAME = dict(expect=["no differences"], absent=["@@", "tracked"])
case("reader-run-splits", "The same sentences cut into runs at different places, as happens when a document is edited and re-saved.",
     note(DEADLINE, P("The ", R("core team", b=True), " consists of four engineers.")),
     note(P(split_runs(DEADLINE, [3, 4, 12, 13, 30, 47])), P(R("T") + R("he ") + R("core", b=True) + R(" te", b=True) + R("am", b=True) + R(" consists of ") + R("four engineers."))), **SAME)
case("reader-revision-ids", "Revision-save ids (rsid attributes) on every paragraph, run and table row.",
     rich(), rich(post=lambda parts: retag(parts, with_rsids)), **SAME)
NOISE = ('<w:proofErr w:type="spellStart"/>', '<w:proofErr w:type="spellEnd"/>', '<w:bookmarkStart w:id="0" w:name="_GoBack"/><w:bookmarkEnd w:id="0"/>',
         '<w:proofErr w:type="gramStart"/>', '<w:proofErr w:type="gramEnd"/>')
case("reader-proofing-marks-and-bookmarks", "Spelling and grammar marks, bookmarks, a rendered-page-break hint and language tags between and inside the runs.",
     note(DEADLINE, REVIEW),
     docx(P(R("The deadline for the "), NOISE[0], R("first", extra='<w:lang w:val="en-US"/><w:noProof/>'), NOISE[1], R(" milestone is "), NOISE[2],
            R(raw="<w:lastRenderedPageBreak/>") + R("Friday 14 March.")), P(NOISE[3], R(REVIEW, extra='<w:lang w:val="en-GB"/>'), NOISE[4])), **SAME)
case("reader-namespace-prefixes", "Every part written with another namespace prefix (ns0: instead of w:), as XML libraries do.",
     rich(), rich(post=lambda parts: retag(parts, other_prefix)), **SAME)
case("reader-default-namespace", "The main vocabulary written as the default namespace, without any prefix on elements.",
     rich(), rich(post=lambda parts: retag(parts, default_namespace)), **SAME)
case("reader-strict-namespaces", "The same document as Strict Open XML: purl.oclc.org namespaces, and lengths written with units (595.3pt, 11pt).",
     rich(), rich(post=strict), **SAME)
case("reader-direct-vs-character-style", "Bold applied directly on one side, through the Strong character style on the other: the same to a reader.",
     doc(timeline=[P("The deadline for the first milestone is ", R("Friday", b=True), " 14 March."), P(REVIEW)]), STRONG(), **SAME)
case("reader-defaults-vs-normal-style", "Font, size and spacing set in the document defaults on one side, in the Normal style on the other.",
     doc(), doc(styles=styles_xml({"Normal": dict(rpr=DEFAULT_RPR, ppr=DEFAULT_PPR)}, default_rpr="", default_ppr="")), **SAME)
FLAT = {"Heading1": dict(based=None, rpr='<w:rFonts w:ascii="Calibri Light" w:hAnsi="Calibri Light"/><w:color w:val="2F5496"/><w:sz w:val="32"/><w:i/>',
                         ppr='<w:keepNext/><w:spacing w:before="240" w:after="0"/><w:jc w:val="left"/><w:outlineLvl w:val="0"/>')}
case("reader-based-on-chain-flattened", "A heading style that inherits italics from Normal on one side, and states everything itself (based on nothing) on the other.",
     doc(styles=styles_xml({"Normal": dict(rpr="<w:i/>")})),
     doc(styles=styles_xml({"Normal": dict(rpr="<w:i/>"), "Title": dict(rpr='<w:rFonts w:asciiTheme="majorHAnsi" w:hAnsiTheme="majorHAnsi"/><w:sz w:val="56"/><w:i w:val="true"/>'), **FLAT})), **SAME)
case("reader-on-off-spellings", "On/off properties spelled <w:b/>, w:val=\"1\", \"true\" and \"on\"; off spelled \"0\", \"false\" or left out.",
     note(P(R("Bold", b=True), R(" and "), R("italic", i=True), R(" and "), R("plain"), R(" text."))),
     note(P(R("Bold", extra='<w:b w:val="true"/>'), R(" and "), R("italic", extra='<w:i w:val="on"/>'), R(" and "), R("plain", extra='<w:b w:val="0"/><w:i w:val="false"/><w:strike w:val="off"/>'), R(" text."))),
     **SAME)
case("reader-theme-font-vs-named-font", "The body font named through the theme on one side (minorHAnsi), by its name on the other (Calibri).",
     doc(), doc(styles=styles_xml(default_rpr='<w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/><w:sz w:val="22"/>')), **SAME)
case("reader-hyperlink-element-vs-field", "A hyperlink stored as a w:hyperlink element on one side, as a HYPERLINK field on the other.",
     note(P("See ", LINK("rIdL1", "the project wiki"), " for details."), links={"rIdL1": "https://wiki.example.com/plan"}),
     note(P("See ", FIELD('HYPERLINK "https://wiki.example.com/plan"', "the project wiki", rstyle="Hyperlink"), " for details.")), **SAME)
case("reader-content-controls", "Paragraphs and runs wrapped in content controls, smart tags and custom XML.",
     note(DEADLINE, REVIEW, RISK),
     docx(f'<w:sdt><w:sdtPr><w:alias w:val="Deadline"/><w:rPr><w:b/></w:rPr></w:sdtPr><w:sdtContent>{P(DEADLINE)}</w:sdtContent></w:sdt>',
          P("Progress is reviewed ", f'<w:smartTag w:uri="urn:x" w:element="time">{R("every two weeks")}</w:smartTag>', " by the ",
            f'<w:sdt><w:sdtPr/><w:sdtContent>{R("steering committee")}</w:sdtContent></w:sdt>', "."),
          f'<w:customXml w:uri="urn:x" w:element="risk">{P(RISK)}</w:customXml>'), **SAME)
case("reader-part-names-and-absolute-targets", "The main part under another name, and relationship targets written as absolute paths.",
     rich(), rich(main="word/main-document.xml", post=lambda parts: {k: (v.replace('Target="', 'Target="/word/').replace('Target="/word/http', 'Target="http')
                                                                       if k == "word/_rels/main-document.xml.rels" else v) for k, v in parts.items()}), **SAME)
LOCAL_IDS = {"Normal": "Standard", "Heading1": "berschrift1", "Title": "Titel", "ListParagraph": "Listenabsatz", "Strong": "Fett"}
localise = lambda x: re.sub(r'<w:(pStyle|rStyle) w:val="(\w+)"/>', lambda m: f'<w:{m[1]} w:val="{LOCAL_IDS.get(m[2], m[2])}"/>', x)
case("reader-style-ids-localised", "Style ids as a German Word writes them (berschrift1, Standard); the style names are the same.",
     rich(), rich(styles=styles_xml(ids=LOCAL_IDS), post=lambda parts: retag(parts, localise)), **SAME)
case("reader-numbering-ids-renumbered", "The same two lists with their numbering definitions and instance ids renumbered and reordered.",
     checklist([STEPS[0], BULLET(STEPS[1], level=1), NUMBERED(STEPS[2]), NUMBERED(STEPS[3], level=1)]),
     checklist([BULLET(STEPS[0], num=7), BULLET(STEPS[1], level=1, num=7), BULLET(STEPS[2], num=4), BULLET(STEPS[3], level=1, num=4)],
               numbering=numbering_xml(order=(1, 0), num_ids=(7, 4))), **SAME)
case("reader-list-level-implied", "A first-level list item with its level written out on one side and left to default on the other.",
     checklist(), checklist(make=lambda t: P(t, style="ListParagraph", extra='<w:numPr><w:numId w:val="1"/></w:numPr>')), **SAME)
ALT = ('<mc:AlternateContent><mc:Choice Requires="wps"><w:r><w:t>100 euros</w:t></w:r></mc:Choice>'
       '<mc:Fallback><w:r><w:t>100 euros</w:t></w:r></mc:Fallback></mc:AlternateContent>')
case("reader-alternate-content", "Content stored twice, as a modern version and a fallback for old readers: read once.",
     note("Total due: 100 euros"), docx(P(R("Total due: "), ALT)), **SAME)
BOX = lambda inner: P("See the box.", R(raw=inner))
WPS = ('<mc:AlternateContent><mc:Choice Requires="wps"><w:drawing><wp:anchor behindDoc="0"><wp:extent cx="1800000" cy="900000"/><wp:wrapSquare wrapText="bothSides"/>'
       '<wp:docPr id="3" name="Text Box 3"/><a:graphic><a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><wps:wsp>'
       f'<wps:txbx><w:txbxContent>{P("Remember to sign both copies.")}</w:txbxContent></wps:txbx></wps:wsp></a:graphicData></a:graphic></wp:anchor></w:drawing></mc:Choice>'
       f'<mc:Fallback><w:pict><v:shape style="width:141.7pt;height:70.85pt"><v:textbox><w:txbxContent>{P("Remember to sign both copies.")}</w:txbxContent></v:textbox></v:shape></w:pict></mc:Fallback>'
       "</mc:AlternateContent>")
VML_BOX = f'<w:pict><v:shape style="width:141.7pt;height:70.85pt"><v:textbox><w:txbxContent>{P("Remember to sign both copies.")}</w:txbxContent></v:textbox></v:shape></w:pict>'
case("reader-text-box-modern-vs-legacy", "A text box saved by a current Word (drawing plus VML fallback) and by an old one (VML only): its text is read once either way.",
     docx(BOX(VML_BOX), P(REVIEW)), docx(BOX(WPS), P(REVIEW)), **SAME)
DATED = lambda day: P("Printed on ", FIELD("DATE \\@ \"d MMMM yyyy\"", day), " from ", SIMPLE_FIELD("FILENAME", "plan-" + day[:2].strip() + ".docx"), ".")
case("reader-volatile-fields", "Page numbers, page counts, the date and the file name are fields whose stored results depend on when and where the file was saved.",
     docx(DATED("3 March 2020"), P(DEADLINE), footers=PAGE_FOOTER("1")), docx(DATED("17 June 2021"), P(DEADLINE), footers=PAGE_FOOTER("12")), **SAME)
case("reader-simple-vs-complex-field", "A cross-reference stored as a simple field on one side and as a begin/separate/end field on the other.",
     note(P("As agreed in ", SIMPLE_FIELD("REF _Ref123 \\h", "section 2"), ", the work starts in May.")),
     note(P("As agreed in ", FIELD("REF _Ref123 \\h", "section 2"), ", the work starts in May.")), **SAME)
case("reader-character-references", "Characters written literally on one side and as numeric character references on the other.",
     note("Fish & chips — £5 (café)"), docx("<w:p><w:r><w:t>Fish &#38; chips &#x2014; &#163;5 (caf&#xE9;)</w:t></w:r></w:p>"), **SAME)
case("reader-empty-runs", "Empty runs, runs holding only properties, and empty text elements scattered through a paragraph.",
     note(DEADLINE),
     docx("<w:p><w:r/>" + R("The deadline ") + "<w:r><w:rPr><w:b/></w:rPr></w:r>" + R("for the first milestone ") + '<w:r><w:t xml:space="preserve"></w:t></w:r>'
          + R("is Friday 14 March.") + "<w:r><w:rPr><w:i/></w:rPr><w:t/></w:r></w:p>"), **SAME)
case("reader-paragraph-mark-formatting", "The (invisible) paragraph mark is bold and red on one side.",
     note(DEADLINE, REVIEW), docx(P(DEADLINE, extra='<w:rPr><w:b/><w:color w:val="FF0000"/></w:rPr>'), P(REVIEW)), **SAME)
case("reader-complex-script-properties", "Bold and size set for complex scripts only (bCs, szCs), which Latin text does not use.",
     note(DEADLINE), docx(P(R(DEADLINE, extra='<w:bCs/><w:iCs/><w:szCs w:val="40"/>'))), **SAME)
case("reader-footnote-ids-renumbered", "Two footnotes with other ids, stored in the opposite order in the footnotes part.",
     doc(**NOTED("Subject to approval by the board.", "Meetings are held on Tuesdays.")),
     doc(timeline=[P(DEADLINE, FN(9)), P(REVIEW, FN(5))], footnotes={5: "Meetings are held on Tuesdays.", 9: "Subject to approval by the board."}), **SAME)
case("reader-comment-ids-renumbered", "Two comments with other ids, stored in the opposite order in the comments part.",
     docx(P(CMT(0, "The deadline"), " is ", CMT(1, "Friday"), "."), comments={0: ASK, 1: ("Sam Planner", "Or Monday?")}),
     docx(P(CMT(8, "The deadline"), " is ", CMT(3, "Friday"), "."), comments={3: ("Sam Planner", "Or Monday?"), 8: ASK}), **SAME)
case("reader-image-part-renamed", "The picture file under another name and relationship id; the bytes are the same.",
     brand(LOGO), brand(IMG("rId77", alt="Company logo", pic_id=12), media={"rId77": ("picture-of-logo.png", RED)}), **SAME)
case("reader-indent-and-alignment-spellings", "Indents as left/right or start/end, and left alignment stated or left to default.",
     note(P(DEADLINE, extra='<w:ind w:left="720" w:right="360" w:hanging="360"/>'), P(REVIEW)),
     note(P(DEADLINE, extra='<w:ind w:start="720" w:end="360" w:hanging="360"/><w:jc w:val="start"/>'), P(REVIEW, align="left")), **SAME)
case("reader-zip-stored", "The same parts stored in the archive without compression.", rich(), rich(stored=True), **SAME)
case("reader-settings-and-properties", "Different settings (zoom, compatibility flags, the list of revision ids) and document properties.",
     rich(), rich(settings='<w:zoom w:percent="140"/><w:rsids><w:rsidRoot w:val="00A1B2C3"/><w:rsid w:val="00D4E5F6"/></w:rsids><w:compat><w:compatSetting w:name="compatibilityMode" w:val="15"/></w:compat>',
                  raw_parts={"docProps/app.xml": XML + '<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"><Application>Other Word Processor</Application><TotalTime>42</TotalTime></Properties>'}),
     **SAME)
everything = lambda parts: retag(retag(parts, with_rsids), other_prefix)
case("reader-saved-by-another-application", "Everything at once: other prefixes, revision ids, localised style ids, uncompressed parts.",
     rich(), rich(styles=styles_xml(ids=LOCAL_IDS), post=lambda parts: everything(retag(parts, localise)), stored=True), **SAME)

# Found by re-saving the corpus with LibreOffice.
GRID_STYLE = [("PlainGrid", "table", "Plain Grid", None, '<w:rFonts w:ascii="Georgia" w:hAnsi="Georgia"/><w:sz w:val="20"/>', '<w:spacing w:after="0" w:line="240" w:lineRule="auto"/>', "")]
DIRECT_CELL = dict(extra='<w:spacing w:after="0" w:line="240" w:lineRule="auto"/>')
styled_table = lambda rows, style=True: (
    f'<w:tbl><w:tblPr>{"<w:tblStyle w:val=" + chr(34) + "PlainGrid" + chr(34) + "/>" if style else ""}<w:tblW w:w="0" w:type="auto"/></w:tblPr>'
    f'<w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid>{"".join(rows)}</w:tbl>')
case("reader-table-style-vs-direct", "Spacing, font and size of the text in a table set by the table style on one side, written out on every paragraph and run on the other (as LibreOffice saves it).",
     docx(P(INTRO), styled_table([TR("Warehouse", "Stock"), TR("Rotterdam", "140")]), P(REVIEW), styles=styles_xml(add=GRID_STYLE)),
     docx(P(INTRO), styled_table([TR(*[TC(P(R(t, font="Georgia", size=10), **DIRECT_CELL)) for t in row]) for row in (("Warehouse", "Stock"), ("Rotterdam", "140"))], style=False),
          P(REVIEW), styles=styles_xml(add=GRID_STYLE)), **SAME)
case("format-table-style-redefined", "The style of a table gets a larger font: the text in its cells changes with it.",
     docx(P(INTRO), styled_table([TR("Warehouse", "Stock")]), styles=styles_xml(add=GRID_STYLE)),
     docx(P(INTRO), styled_table([TR("Warehouse", "Stock")]),
          styles=styles_xml(add=[GRID_STYLE[0][:4] + ('<w:rFonts w:ascii="Georgia" w:hAnsi="Georgia"/><w:sz w:val="24"/>',) + GRID_STYLE[0][5:]])),
     expect=["~ format table 1 R1C1: size 10pt → 12pt", "~ format table 1 R1C2: size 10pt → 12pt", "formatting: 2 changes"], absent=["¶"])
case("reader-fonts-for-other-scripts", "Fonts named for complex and East Asian scripts only (one of them empty, as LibreOffice writes it) do not change the font of Latin text.",
     note(DEADLINE, REVIEW),
     docx(P(R(DEADLINE, extra='<w:rFonts w:eastAsia="Calibri" w:cs=""/>')), P(R(REVIEW, extra='<w:rFonts w:cs="Arial" w:eastAsia="SimSun"/>'))), **SAME)
TWO_SECTIONS = lambda second_refs, extra=None: docx(
    P("Part one of the report."), P(SCOPE, extra=sect_pr('<w:headerReference w:type="default" r:id="rIdHa"/>')), P("Part two of the report."), P(OUT),
    sect_refs=second_refs,
    extra_story={"rIdHa": ("header1.xml", "hdr", [P("Annual report", style="Header")], {}), **(extra or {})})
case("reader-section-header-inherited-vs-repeated", "The second section carries on with the first section's header on one side, and has its own identical copy on the other (as LibreOffice saves it).",
     TWO_SECTIONS(""), TWO_SECTIONS('<w:headerReference w:type="default" r:id="rIdHb"/>', {"rIdHb": ("header2.xml", "hdr", [P("Annual report", style="Header")], {})}), **SAME)
case("header-second-section-gets-its-own", "The second section, which carried on with the first section's header, gets a header of its own.",
     TWO_SECTIONS(""), TWO_SECTIONS('<w:headerReference w:type="default" r:id="rIdHb"/>', {"rIdHb": ("header2.xml", "hdr", [P("Annual report — appendix", style="Header")], {})}),
     expect=["@@ header (section 2) (added) @@", "+ ¶1: Annual report — appendix", "paragraphs: 1 added"], absent=["@@ header @@"])

# --------------------------------------------------------------------------
# real-: files saved by Microsoft Word and by LibreOffice (see real/README.md)


def real(name):
    with open(os.path.join(REAL, name), "rb") as f:
        return f.read()


def edited(data, part, *replacements, binary=None):
    """`data` with text replaced in one part (or the part's bytes swapped). Everything else stays byte for byte."""
    src = zipfile.ZipFile(io.BytesIO(data))
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as dst:
        for item in src.infolist():
            body = src.read(item.filename)
            if item.filename == part:
                if binary is not None:
                    body = binary
                else:
                    text = body.decode("utf-8")
                    for old, new in replacements:
                        assert old in text, f"{part} does not contain {old!r}"
                        text = text.replace(old, new)
                    body = text.encode("utf-8")
            info = zipfile.ZipInfo(item.filename, date_time=STAMP)
            info.compress_type = item.compress_type
            info.external_attr = 0o644 << 16
            dst.writestr(info, body)
    return out.getvalue()


def transitional(data):
    """A Strict document with its namespaces rewritten to the transitional ones."""
    swap = lambda x: re.sub(r"http://purl\.oclc\.org/ooxml/(\w+)/", r"http://schemas.openxmlformats.org/\1/2006/", x)
    src = zipfile.ZipFile(io.BytesIO(data))
    return zip_parts({i.filename: swap(src.read(i.filename).decode("utf-8")) if i.filename.endswith((".xml", ".rels")) else src.read(i.filename)
                      for i in src.infolist()})


case("real-word-resaved", "A document saved by Word 2016 (comments, a hyperlink, a picture, styles), and the same file opened and saved again by python-docx.",
     real("word-comments.docx"), real("word-comments.resaved.docx"), **SAME)
case("real-word-header-footer-resaved", "A two-section Word document with header and footer, re-saved by python-docx.",
     real("word-header-footer.docx"), real("word-header-footer.resaved.docx"), **SAME)
case("real-word-edited-with-python-docx", "A Word document edited with python-docx: a word corrected, a paragraph added, two header cells filled in and a row added to the first table.",
     real("word-paragraphs-and-tables.docx"), real("word-paragraphs-and-tables.edited.docx"),
     expect=["paragraphs: 1 changed, 1 added", "table cells: 2 changed", "table rows: +1", "~ ¶1: Lorem ipsum dolor sit amet, [-consectetur-]{+consetetur+} adipiscing elit.",
             "+ ¶2: Added with python-docx between the two tables.", "~ table 1 R1C1: {+Name+}", "~ table 1 R1C2: {+Role+}", "+ table 1 row 3: Dana | Reviewer"],
     absent=["format", "styles", "header", "footer", "- table"])
BLANK_ROWS = [["Name", "Role"], ["", ""], ["", ""], ["", ""]]
case("table-template-row-filled", "A form with three blank rows; the first is filled in. The blank rows are all alike, yet it is the first that changed.",
     prices(BLANK_ROWS), prices([BLANK_ROWS[0], ["Dana", "Reviewer"], ["", ""], ["", ""]]),
     expect=["table cells: 2 changed", "~ table 1 R2C1: {+Dana+}", "~ table 1 R2C2: {+Reviewer+}"], absent=["row"])
case("table-blank-row-removed", "One of three blank rows deleted.",
     prices(BLANK_ROWS), prices(BLANK_ROWS[:3]), expect=["table rows: -1"], absent=["~", "+ table"])
case("real-word-footnote-edited", "A Word document with two footnotes; one word of the first footnote is changed.",
     real("word-footnotes.docx"), edited(real("word-footnotes.docx"), "word/footnotes.xml", ("walks into a bar", "walks into a café")),
     expect=["paragraphs: 1 changed", "@@ footnotes @@", "~ ¶1: A tachyon walks into a [-bar-]{+café+}."], absent=["body", "format"])
case("real-word-strict-vs-transitional", "A document Word saved as Strict Open XML, against the same file with its namespaces rewritten to the usual transitional ones.",
     real("word-strict.docx"), transitional(real("word-strict.docx")), **SAME)
case("real-word-text-box-edited", "A Word document whose text sits in a text box, stored twice (drawing and VML fallback); the text is edited in both.",
     real("word-text-box.docx"), edited(real("word-text-box.docx"), "word/document.xml", ("Datum plane", "Datum plane (revised)")),
     expect=["paragraphs: 1 changed", "~ ¶1: Datum plane{+ (revised)+}"], absent=["¶2"])
case("real-word-list-item-edited", "A bulleted list from Word; one item is renamed.",
     real("word-list.docx"), edited(real("word-list.docx"), "word/document.xml", ("Banana", "Blueberry")),
     expect=["- ¶2: • Banana", "+ ¶2: • Blueberry", "paragraphs: 1 added, 1 removed"], absent=["Apple", "format"])
case("real-word-table-cell-edited", "A two-by-two table from Word; one cell is edited.",
     real("word-table.docx"), edited(real("word-table.docx"), "word/document.xml", ("Bottom right", "Bottom right corner")),
     expect=["table cells: 1 changed", "~ table 1 R2C2: Bottom right{+ corner+}"], absent=["¶"])
case("real-word-picture-replaced", "A Word document holding one small picture; the picture file is swapped for another.",
     real("word-picture.docx"), edited(real("word-picture.docx"), "word/media/image1.png", binary=BLUE),
     expect=["images: 1 changed", "~ image 1: content png 110 bytes sha256:833ba5e2058b → png 74 bytes sha256:"], absent=["size", "paragraphs"])
for _name, _what in [("word-table", "A Word table (its text is spaced by the table style)"), ("word-paragraphs-and-tables", "Word paragraphs and tables, with header and footer"),
                     ("word-footnotes", "A Word document with footnotes"), ("word-list", "A bulleted list from Word"),
                     ("word-picture", "A Word document holding a picture"), ("word-strict", "A Strict Open XML document from Word")]:
    case(f"real-{_name}-resaved-by-libreoffice", f"{_what}, and the same file opened and saved again by LibreOffice 26.2, which rewrites styles, fonts and numbering wholesale.",
         real(_name + ".docx"), real(_name + ".libreoffice.docx"), **SAME)
case("real-word-header-footer-resaved-by-libreoffice", "A two-section Word document re-saved by LibreOffice 26.2, which gives the second section its own copies of the headers and drops the empty paragraph that held the section break.",
     real("word-header-footer.docx"), real("word-header-footer.libreoffice.docx"),
     expect=["paragraphs: 1 removed", "- ¶2: (empty paragraph)"], absent=["header", "footer", "format"])
case("real-libreoffice-resaved", "Two tables saved by LibreOffice 25.2, and the same file opened and saved again by python-docx.",
     real("libreoffice-25.2-tables.docx"), real("libreoffice-25.2-tables.resaved.docx"), **SAME)
case("real-libreoffice-lists-resaved", "Bulleted lists saved by LibreOffice 25.2 on a Mac, re-saved by python-docx.",
     real("libreoffice-25.2-lists.docx"), real("libreoffice-25.2-lists.resaved.docx"), **SAME)
case("real-libreoffice-old-version-resaved", "A letter template saved by LibreOffice 4.2 (2014), re-saved by python-docx.",
     real("libreoffice-4.2-letter.docx"), real("libreoffice-4.2-letter.resaved.docx"), **SAME)
case("real-libreoffice-table-cell-edited", "Seven copies of a table saved by LibreOffice; the same word is replaced in each.",
     real("libreoffice-25.2-tables.docx"), edited(real("libreoffice-25.2-tables.docx"), "word/document.xml", ("<w:t>Spacing</w:t>", "<w:t>Padding</w:t>")),
     expect=["table cells: 7 changed", "~ table 1 R2C3: [-Spacing-]{+Padding+}", "~ table 7 R2C3: [-Spacing-]{+Padding+}"], absent=["format", "¶", "row"])
case("real-libreoffice-list-item-edited", "A LibreOffice document with bulleted lists; a few words of one item are changed.",
     real("libreoffice-25.2-lists.docx"), edited(real("libreoffice-25.2-lists.docx"), "word/document.xml", ("could not be found on the server", "does not exist on the server")),
     expect=["paragraphs: 1 changed", "~ ¶6: 404 Not Found: The requested resource [-could-]{+does+} not [-be found-]{+exist+} on the server."], absent=["format"])
case("real-libreoffice-rtl-text-edited", "Right-to-left Arabic text with hyperlinks, saved by LibreOffice 24.2; a Latin word inside it is changed.",
     real("libreoffice-24.2-rtl.docx"), edited(real("libreoffice-24.2-rtl.docx"), "word/document.xml", ("Reino de España", "Reino de Espana")),
     expect=["paragraphs: 1 changed", "Reino de [-España-]{+Espana+}"], absent=["format", "¶2"])
case("real-libreoffice-comment-edited", "A comment saved by LibreOffice 6.0; its second line is edited.",
     real("libreoffice-6.0-comment.docx"), edited(real("libreoffice-6.0-comment.docx"), "word/comments.xml", ("This is the second line", "This is the last line")),
     expect=["@@ comments › Unbekannter Autor @@", "~ ¶3: This is the [-second-]{+last+} line"])
case("real-libreoffice-linked-picture-resized", "A linked (not embedded) picture saved by LibreOffice 3.5; it is made larger.",
     real("libreoffice-3.5-linked-picture.docx"), edited(real("libreoffice-3.5-linked-picture.docx"), "word/document.xml", ('cx="95250" cy="95250"', 'cx="190500" cy="190500"')),
     expect=["images: 1 changed", "~ image 1: size 0.26×0.26 cm → 0.53×0.53 cm"], absent=["content"])

# --------------------------------------------------------------------------
# scenario-: realistic revisions with several kinds of change at once

CONTRACT = lambda fee, term, extra=(), bold_fee=False, notice="30 days": [
    P("Service Agreement", style="Title"),
    P("This agreement is made between Acme Ltd (the Supplier) and Birch & Co (the Client)."),
    H("1 Services"), P("The Supplier will operate and maintain the billing platform on behalf of the Client."),
    NUMBERED("Monitoring of the platform around the clock."), NUMBERED("Monthly reporting on availability and incidents."), *extra,
    H("2 Fees"), P("The Client will pay a monthly fee of ", R(fee, b=bold_fee), " euros, invoiced in arrears."),
    TBL(["Service level", "Response time"], ["Critical", "1 hour"], ["Normal", term]),
    H("3 Term and termination"), P(f"Either party may terminate this agreement with {notice} written notice."),
]
case("scenario-contract-revision", "A contract revised: the fee raised and emphasised, a service added to the list, a response time changed, the notice period extended, and a reviewer's comment.",
     docx(*CONTRACT("4,500", "2 working days"), numbering=numbering_xml(), headers={"default": [P("Draft 1 — for discussion", style="Header")]}),
     docx(*[x if "written notice" not in x else P("Either party may terminate this agreement with ", CMT(0, "90 days"), " written notice.")
            for x in CONTRACT("4,950", "1 working day", extra=[NUMBERED("Quarterly security review of the platform.")], bold_fee=True, notice="90 days")],
          numbering=numbering_xml(), headers={"default": [P("Draft 2 — for discussion", style="Header")]}, comments={0: ("Dana Reviewer", "Legal asked for 90 days.")}),
     expect=["paragraphs: 3 changed, 2 added", "table cells: 1 changed", "@@ body › 1 Services @@", "+ ¶7: #. Quarterly security review of the platform.",
             "@@ body › 2 Fees @@", "[-4,500-]{+4,950+}", "~ table 1 R3C2: [-2-]{+1+} working [-days-]{+day+}", "@@ body › 3 Term and termination @@",
             "[-30-]{+90+} days written notice", "@@ header @@", "~ ¶1: Draft [-1-]{+2+} — for discussion", '@@ comments (added) › Dana Reviewer on "90 days" @@'])
case("scenario-report-restructured", "A report restructured: a section moved to the end under a new heading, a figure changed in passing, a table row removed.",
     docx(*plan(after=[H("4 Stock"), P("Stock levels at the end of the month:"), TBL(*STOCK)])),
     docx(P("Migration Plan", style="Title"), P(INTRO), H("2 Timeline"), P(DEADLINE), P(REVIEW), H("3 Risks"), P(RISK), P(BUDGET.replace("120,000", "135,000")),
          H("4 Stock"), P("Stock levels at the end of the month:"), TBL(STOCK[0], STOCK[1]), H("5 Out of scope"), P(SCOPE), P(OUT)),
     expect=["paragraphs: 1 changed, 1 added, 1 removed, 2 moved", "table rows: -1", "- table 1 row 3: Leeds | 75", "[-120,000-]{+135,000+}",
             "@@ body › 5 Out of scope @@", "+ ¶11: 5 Out of scope", "> ¶12 (moved from ¶4): " + SCOPE, "- ¶3: 1 Scope"])
REBRAND = styles_xml({"Heading1": dict(rpr='<w:rFonts w:ascii="Georgia" w:hAnsi="Georgia"/><w:color w:val="006644"/><w:sz w:val="32"/>'),
                      "Title": dict(rpr='<w:rFonts w:ascii="Georgia" w:hAnsi="Georgia"/><w:color w:val="006644"/><w:sz w:val="56"/>')})
LOGO_HEADER = lambda data: dict(extra_story={"rIdH9": ("header9.xml", "hdr", [P(LOGO, style="Header")], {"rIdI1": ("logo.png", data)})},
                                sect_refs='<w:headerReference w:type="default" r:id="rIdH9"/>')
case("scenario-template-rebrand", "A template rebranded: heading and title styles get a new font and colour, the header logo is replaced, the margins widen. Not a word of text changes.",
     doc(**LOGO_HEADER(RED)), doc(styles=REBRAND, page=dict(A4, margins=(1440, 1800, 1440, 1800)), **LOGO_HEADER(GREEN)),
     expect=["images: 1 changed · styles: 2 changes · page setup: 1 change", "@@ document @@", "@@ styles @@",
             "~ style heading 1: font Calibri Light → Georgia; color 2F5496 → 006644", "~ style Title: font Calibri Light → Georgia; color auto → 006644",
             "@@ header @@", '~ image 1 "Company logo": content png'], absent=["paragraphs", "format ¶", "body"])

# --------------------------------------------------------------------------
# Files that must be rejected, and the message each must produce.

_types_only = zip_parts({"[Content_Types].xml": XML + "<Types/>", "hello.txt": "just a zip"})
INVALID_FILES = {
    "not-a-zip.docx": (b"This is plain text with a .docx name.\n", "not a valid docx"),
    "truncated.docx": (doc()[:900], "not a valid docx"),
    "legacy-doc-header.docx": (bytes.fromhex("d0cf11e0a1b11ae1") + b"\0" * 504, "not a valid docx"),
    "zip-without-document.docx": (_types_only, "missing document part"),
    "truncated-document-xml.docx": (docx(P(DEADLINE), post=lambda parts: {k: (v[: v.index("</w:r>")] if k == "word/document.xml" else v) for k, v in parts.items()}),
                                    "truncated or malformed"),
    "malformed-styles-xml.docx": (docx(P(DEADLINE), styles=XML + f"<w:styles {NS}><w:style></w:styles>"), "word/styles.xml: truncated or malformed"),
    "document-without-body.docx": (docx(P(DEADLINE), post=lambda parts: {k: (XML + f"<w:document {NS}/>" if k == "word/document.xml" else v) for k, v in parts.items()}),
                                   "no document body"),
}


def write(only=""):
    """Write the docx cases and the invalid .docx files. generate.py calls this too."""
    names = [c["name"] for c in REGISTRY]
    assert len(names) == len(set(names)), "duplicate case names"
    os.makedirs(CASES, exist_ok=True)
    if not only:
        for stale in sorted(d for d in set(os.listdir(CASES)) - set(names) if d.startswith("docx-")):
            shutil.rmtree(os.path.join(CASES, stale))
            print("removed stale case", stale)
    for c in REGISTRY:
        if only not in c["name"]:
            continue
        d = os.path.join(CASES, c["name"])
        os.makedirs(d, exist_ok=True)
        for side in ("old", "new"):
            with open(os.path.join(d, side + ".docx"), "wb") as f:
                f.write(c[side])
        meta = {k: c[k] for k in ("description", "args", "expect", "absent")}
        if c["known_bug"]:
            meta["known_bug"] = c["known_bug"]
        with open(os.path.join(d, "case.json"), "w", encoding="utf-8") as f:
            json.dump(meta, f, indent=2, ensure_ascii=False)
            f.write("\n")
    # The manifest of invalid files is shared with generate.py: keep its entries, replace ours.
    os.makedirs(INVALID, exist_ok=True)
    path = os.path.join(INVALID, "expected-errors.json")
    manifest = {}
    if os.path.exists(path):
        with open(path, encoding="utf-8") as f:
            manifest = {k: v for k, v in json.load(f).items() if not k.endswith(".docx")}
    for name, (data, message) in INVALID_FILES.items():
        with open(os.path.join(INVALID, name), "wb") as f:
            f.write(data)
        manifest[name] = message
    with open(path, "w") as f:
        json.dump(manifest, f, indent=2)
        f.write("\n")
    return len(REGISTRY)


if __name__ == "__main__":
    print(f"{write(sys.argv[1] if len(sys.argv) > 1 else '')} docx cases, {len(INVALID_FILES)} invalid files")
