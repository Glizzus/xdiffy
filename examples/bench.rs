//! In-process benchmark: `cargo run --release --example bench [REPS] [OLD NEW | large | docx | large-docx]`.
//!
//! Without files it runs every workbook pair of the test corpus (with the
//! options its case.json asks for) and reports the average time per pair spent
//! reading, diffing and rendering. `docx` runs the document pairs of the
//! corpus instead; `large` and `large-docx` run one generated pair of big
//! workbooks or documents. Set XDIFFY_BENCH_TOP=N to list the N slowest cases.
//!
//! For CI (see .github/workflows/bench.yml): XDIFFY_BENCH_CORPUS points at a
//! corpus other than this checkout's, and XDIFFY_BENCH_OUT names a file to
//! write the timings to, as JSON in microseconds.

use std::path::Path;
use std::time::{Duration, Instant};
use xdiffy::diff::{Options, diff};
use xdiffy::render::{self, RenderOptions};

struct Pair {
    name: String,
    old: Vec<u8>,
    new: Vec<u8>,
    opt: Options,
    spent: Duration,
}

impl Pair {
    fn new(name: String, old: Vec<u8>, new: Vec<u8>) -> Pair {
        Pair { name, old, new, opt: Options::default(), spent: Duration::ZERO }
    }
}

/// The corpus pairs of one kind: workbooks, or documents (the `docx-` cases).
fn corpus(documents: bool) -> Vec<Pair> {
    let root = match std::env::var_os("XDIFFY_BENCH_CORPUS") {
        Some(dir) => Path::new(&dir).join("cases"),
        None => Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus/cases"),
    };
    let mut dirs: Vec<_> = std::fs::read_dir(root).unwrap().map(|e| e.unwrap().path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    let ext = if documents { "docx" } else { "xlsx" };
    dirs.iter()
        .filter(|d| d.join(format!("old.{ext}")).exists())
        .map(|d| {
            let meta: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(d.join("case.json")).unwrap()).unwrap();
            let mut opt = Options::default();
            for a in meta["args"].as_array().unwrap() {
                match a.as_str().unwrap() {
                    "--no-style" => opt.styles = false,
                    "--no-layout" => opt.layout = false,
                    "--content-only" => (opt.styles, opt.layout) = (false, false),
                    "--cached-values" => opt.cached_values = true,
                    "--no-align" => opt.align = false,
                    s if s.starts_with("--sheet=") => opt.sheets.push(s["--sheet=".len()..].to_string()),
                    other => panic!("unsupported arg {other}"),
                }
            }
            Pair {
                name: d.file_name().unwrap().to_string_lossy().into_owned(),
                old: std::fs::read(d.join(format!("old.{ext}"))).unwrap(),
                new: std::fs::read(d.join(format!("new.{ext}"))).unwrap(),
                opt,
                spent: Duration::ZERO,
            }
        })
        .collect()
}

/// One workbook of the generated pair: three sheets of text, numbers and a
/// formula per row. The new one has a row inserted and a cell edited now and then.
fn large_workbook(new: bool) -> Vec<u8> {
    const ROWS: u32 = 12_000;
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut next = move |bound: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % bound
    };
    let mut book = rust_xlsxwriter::Workbook::new();
    for s in 0..3 {
        let sheet = book.add_worksheet();
        let mut at = 0u32;
        for r in 0..ROWS {
            if new && s == 0 && r == ROWS / 3 {
                sheet.write(at, 0, "inserted").unwrap();
                at += 1;
            }
            sheet.write(at, 0, format!("key-{s}-{r}")).unwrap();
            for c in 1..9u16 {
                // Drawn for both files alike, so they differ only where edited below.
                let (kind, n) = (next(10), next(5000));
                if new && c == 3 && r % 499 == 0 {
                    sheet.write(at, c, "EDITED").unwrap();
                } else if kind < 3 {
                    sheet.write(at, c, format!("text {n}")).unwrap();
                } else {
                    sheet.write(at, c, n as f64 / 8.0).unwrap();
                }
            }
            sheet.write_formula(at, 9, format!("=SUM(B{0}:I{0})", at + 1).as_str()).unwrap();
            at += 1;
        }
    }
    book.save_to_buffer().unwrap()
}

/// A zip archive with its parts stored uncompressed.
fn stored_zip(parts: &[(&str, &str)]) -> Vec<u8> {
    let (mut out, mut directory) = (Vec::new(), Vec::new());
    for (name, body) in parts {
        let (offset, crc, len) = (out.len() as u32, crc32fast::hash(body.as_bytes()), body.len() as u32);
        let mut header = Vec::new();
        for field in [20u16, 0, 0, 0, 0x21] {
            header.extend(field.to_le_bytes());
        }
        for field in [crc, len, len] {
            header.extend(field.to_le_bytes());
        }
        header.extend((name.len() as u16).to_le_bytes());
        header.extend(0u16.to_le_bytes());
        out.extend(0x0403_4b50u32.to_le_bytes());
        out.extend(&header);
        out.extend(name.as_bytes());
        out.extend(body.as_bytes());
        directory.extend(0x0201_4b50u32.to_le_bytes());
        directory.extend(20u16.to_le_bytes());
        directory.extend(&header);
        directory.extend([0u8; 10]);
        directory.extend(offset.to_le_bytes());
        directory.extend(name.as_bytes());
    }
    let at = out.len() as u32;
    out.extend(&directory);
    out.extend(0x0605_4b50u32.to_le_bytes());
    out.extend([0u8; 4]);
    out.extend((parts.len() as u16).to_le_bytes());
    out.extend((parts.len() as u16).to_le_bytes());
    out.extend((directory.len() as u32).to_le_bytes());
    out.extend(at.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}

/// One document of the generated pair: a report of 60 sections, each a heading,
/// forty paragraphs cut into runs the way an edited document is, and now and
/// then a table. The new one has words replaced, phrases made bold, paragraphs
/// inserted, removed and moved, and table cells edited.
fn large_document(new: bool) -> Vec<u8> {
    const WORDS: [&str; 24] = [
        "project",
        "deadline",
        "supplier",
        "review",
        "budget",
        "milestone",
        "customer",
        "system",
        "the",
        "of",
        "and",
        "is",
        "for",
        "agreed",
        "quarterly",
        "delivery",
        "report",
        "committee",
        "approved",
        "within",
        "scope",
        "risk",
        "team",
        "plan",
    ];
    const W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move |bound: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % bound
    };
    let mut body = String::new();
    let mut held: Option<String> = None;
    let mut n = 0u32;
    for section in 0..60 {
        body += &format!("<w:p><w:pPr><w:pStyle w:val=\"Heading1\"/></w:pPr><w:r><w:t>{} Section {section}</w:t></w:r></w:p>", section + 1);
        for _ in 0..40 {
            n += 1;
            // Drawn for both files alike, so they differ only where edited below.
            let words: Vec<&str> = (0..30 + next(30)).map(|_| WORDS[next(24) as usize]).collect();
            let cut = (next(10) + 5) as usize;
            let mut para = format!("<w:p w:rsidR=\"00{:06X}\"><w:r><w:t xml:space=\"preserve\">Item {n}: ", next(1 << 24));
            for (k, word) in words.iter().enumerate() {
                if k == cut {
                    let bold = if new && n.is_multiple_of(53) { "<w:b/>" } else { "" };
                    para += &format!(
                        "</w:t></w:r><w:proofErr w:type=\"spellStart\"/><w:r><w:rPr>{bold}<w:i/></w:rPr><w:t xml:space=\"preserve\">"
                    );
                }
                if k == cut + 3 {
                    para += "</w:t></w:r><w:r><w:t xml:space=\"preserve\">";
                }
                para += if new && n.is_multiple_of(37) && k == 20 { "REVISED" } else { word };
                para.push(' ');
            }
            para += "</w:t></w:r></w:p>";
            if new && n.is_multiple_of(401) {
                body += &format!(
                    "<w:p><w:r><w:t>Inserted paragraph {n} about the {} and the {}.</w:t></w:r></w:p>",
                    WORDS[next(8) as usize],
                    "schedule"
                );
            } else {
                next(8);
            }
            match n % 307 {
                // Removed in the new file; moved a few paragraphs down in the new file.
                0 if new => continue,
                100 if new => held = Some(para),
                105 if new => body += &(para + &held.take().unwrap_or_default()),
                _ => body += &para,
            }
        }
        if section % 6 == 0 {
            body += "<w:tbl><w:tblPr><w:tblStyle w:val=\"TableGrid\"/></w:tblPr><w:tblGrid><w:gridCol/><w:gridCol/><w:gridCol/><w:gridCol/></w:tblGrid>";
            for row in 0..40 {
                body += "<w:tr>";
                for col in 0..4 {
                    let value = next(9000);
                    let text = if new && row % 11 == 3 && col == 2 {
                        "edited".to_string()
                    } else {
                        format!("{} {value}", WORDS[(value % 24) as usize])
                    };
                    body += &format!("<w:tc><w:p><w:r><w:t>{text}</w:t></w:r></w:p></w:tc>");
                }
                body += "</w:tr>";
            }
            body += "</w:tbl>";
        }
    }
    let document = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><w:document xmlns:w=\"{W}\"><w:body>{body}<w:sectPr><w:pgSz w:w=\"11906\" w:h=\"16838\"/></w:sectPr></w:body></w:document>"
    );
    let styles = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><w:styles xmlns:w=\"{W}\"><w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii=\"Calibri\" w:hAnsi=\"Calibri\"/><w:sz w:val=\"22\"/></w:rPr></w:rPrDefault><w:pPrDefault><w:pPr><w:spacing w:after=\"160\" w:line=\"259\" w:lineRule=\"auto\"/></w:pPr></w:pPrDefault></w:docDefaults>\
         <w:style w:type=\"paragraph\" w:default=\"1\" w:styleId=\"Normal\"><w:name w:val=\"Normal\"/></w:style>\
         <w:style w:type=\"paragraph\" w:styleId=\"Heading1\"><w:name w:val=\"heading 1\"/><w:basedOn w:val=\"Normal\"/><w:pPr><w:keepNext/><w:outlineLvl w:val=\"0\"/></w:pPr><w:rPr><w:sz w:val=\"32\"/></w:rPr></w:style>\
         <w:style w:type=\"table\" w:styleId=\"TableGrid\"><w:name w:val=\"Table Grid\"/><w:pPr><w:spacing w:after=\"0\" w:line=\"240\" w:lineRule=\"auto\"/></w:pPr></w:style></w:styles>"
    );
    stored_zip(&[
        (
            "[Content_Types].xml",
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/><Override PartName=\"/word/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml\"/></Types>",
        ),
        (
            "_rels/.rels",
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/></Relationships>",
        ),
        (
            "word/_rels/document.xml.rels",
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/></Relationships>",
        ),
        ("word/document.xml", &document),
        ("word/styles.xml", &styles),
    ])
}

fn main() {
    let mut args = std::env::args().skip(1);
    let reps: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(50);
    let mut pairs = match (args.next(), args.next()) {
        (Some(a), None) if a == "large" => vec![Pair::new(a, large_workbook(false), large_workbook(true))],
        (Some(a), None) if a == "large-docx" => vec![Pair::new(a, large_document(false), large_document(true))],
        (Some(a), None) if a == "docx" => corpus(true),
        (Some(a), Some(b)) => vec![Pair::new(a.clone(), std::fs::read(a).unwrap(), std::fs::read(b).unwrap())],
        _ => corpus(false),
    };
    let (mut t_read, mut t_diff, mut t_render) = (Duration::ZERO, Duration::ZERO, Duration::ZERO);
    let mut bytes = 0usize;
    let limited = RenderOptions { max_changes: 150, ..Default::default() };
    for _ in 0..reps {
        for p in &mut pairs {
            let document = [&p.old, &p.new].iter().any(|bytes| xdiffy::ooxml::sniff(bytes) == Some(xdiffy::ooxml::Format::Docx));
            let t0 = Instant::now();
            let (t1, t2);
            if document {
                let (da, db) = xdiffy::docx::read_pair(&p.old, &p.new);
                let (da, db) = (da.unwrap(), db.unwrap());
                t1 = Instant::now();
                let d = xdiffy::diff::doc::diff(&da, &db, "old.docx", "new.docx", &p.opt);
                t2 = Instant::now();
                bytes += render::doc::text(&d, &RenderOptions::default()).len();
                bytes += render::doc::markdown(&d, &limited).len();
                bytes += render::doc::json(&d).len();
            } else {
                let (wa, wb) = xdiffy::xlsx::read_pair(&p.old, &p.new);
                let (wa, wb) = (wa.unwrap(), wb.unwrap());
                t1 = Instant::now();
                let d = diff(&wa, &wb, "old.xlsx", "new.xlsx", &p.opt);
                t2 = Instant::now();
                bytes += render::text::render(&d, &RenderOptions::default()).len();
                bytes += render::markdown::render(&d, &limited).len();
                bytes += render::json(&d).len();
            }
            let t3 = Instant::now();
            t_read += t1 - t0;
            t_diff += t2 - t1;
            t_render += t3 - t2;
            p.spent += t3 - t0;
        }
    }
    let n = reps * pairs.len() as u32;
    println!("{} pairs x {reps} reps ({bytes} bytes rendered)", pairs.len());
    println!("read   {:>10.1?} /pair", t_read / n);
    println!("diff   {:>10.1?} /pair", t_diff / n);
    println!("render {:>10.1?} /pair", t_render / n);
    println!("total  {:>10.1?} /pair", (t_read + t_diff + t_render) / n);
    if let Some(path) = std::env::var_os("XDIFFY_BENCH_OUT") {
        let us = |d: Duration| (d / n).as_secs_f64() * 1e6;
        let json =
            serde_json::json!({ "read": us(t_read), "diff": us(t_diff), "render": us(t_render), "total": us(t_read + t_diff + t_render) });
        std::fs::write(path, json.to_string()).unwrap();
    }
    if let Some(top) = std::env::var("XDIFFY_BENCH_TOP").ok().and_then(|s| s.parse::<usize>().ok()) {
        pairs.sort_by_key(|p| std::cmp::Reverse(p.spent));
        for p in pairs.iter().take(top) {
            println!("{:>10.1?}  {}", p.spent / reps, p.name);
        }
    }
}
