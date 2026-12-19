# Documents saved by real applications

The `docx-real-*` cases use these files. None of them was made for xdiffy: they
come from the test suites of three open-source projects, and are kept here
byte for byte. The application and version are what each file says about
itself in `docProps/app.xml`.

| File | Saved by | From |
|---|---|---|
| `word-comments.docx` | Microsoft Word 2016+ (Windows) | python-docx |
| `word-header-footer.docx` | Microsoft Word 2016+ (Windows) | python-docx |
| `word-paragraphs-and-tables.docx` | Microsoft Word 2016+ (Windows) | python-docx |
| `word-footnotes.docx` | Microsoft Word 2010 | mammoth.js |
| `word-list.docx` | Microsoft Word 2010 | mammoth.js |
| `word-picture.docx` | Microsoft Word 2010 | mammoth.js |
| `word-table.docx` | Microsoft Word 2010 | mammoth.js |
| `word-text-box.docx` | Microsoft Word 2010 | mammoth.js |
| `word-strict.docx` | Microsoft Word 2016+, as Strict Open XML | mammoth.js |
| `libreoffice-3.5-linked-picture.docx` | LibreOffice 3.5 (Linux) | mammoth.js |
| `libreoffice-4.2-letter.docx` | LibreOffice 4.2.3 (Linux) | Apache POI |
| `libreoffice-6.0-comment.docx` | LibreOffice 6.0.7 (Linux) | Apache POI |
| `libreoffice-24.2-rtl.docx` | LibreOffice 24.2.7 (Linux) | Apache POI |
| `libreoffice-25.2-lists.docx` | LibreOffice 25.2.1 (macOS) | Apache POI |
| `libreoffice-25.2-tables.docx` | LibreOffice 25.2.4 (Linux) | Apache POI |

Sources and licences (texts in `licenses/`):

- [python-docx](https://github.com/python-openxml/python-docx), MIT
- [mammoth.js](https://github.com/mwilliamson/mammoth.js), BSD 2-Clause
- [Apache POI](https://github.com/apache/poi) (`test-data/document`), Apache License 2.0

Derived files, made once and kept as they are:

- `*.resaved.docx`: the file opened and saved again with python-docx 1.2.0,
  without changing anything. The diff against the original must be empty.
- `word-paragraphs-and-tables.edited.docx`: edited with python-docx (a word
  corrected, a paragraph added, a table filled in).

The other `docx-real-*` cases change one part of a file as text and leave the
rest of the archive alone; `docx_cases.py` does that each time it runs
(`edited(...)`, `transitional(...)`).

What is not here: the same document saved once by Word and once by
LibreOffice. The two write different default styles and fonts for what they
consider the same document, so such a pair would not diff as empty, and none
could be produced where this corpus was built.
