use super::opendoc::fails_at_the_text_budget;
use super::{docx_of, zip_of};
use crate::tools::doc_extract::ooxml::{docx, pptx};
use crate::tools::doc_extract::xlsx::{column_index, sheet_rows, xlsx};
use crate::tools::doc_extract::{Budget, MAX_COLS, MAX_ROWS_PER_SHEET, MAX_TEXT_BYTES};

// ── Formats ─────────────────────────────────────────────────────────────

#[test]
fn docx_text_keeps_runs_tabs_and_breaks_and_drops_guides() {
    let body = concat!(
        r#"<w:p><w:pPr><w:tabs><w:tab w:val="left" w:pos="720"/></w:tabs></w:pPr>"#,
        r#"<w:r><w:t>Hello</w:t></w:r><w:r><w:tab/><w:t xml:space="preserve">world &amp; &#169;</w:t></w:r></w:p>"#,
        "\n",
        r#"<w:p><w:r><w:t>one</w:t><w:br/><w:t>two</w:t><w:cr/><w:t>three</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:ruby><w:rt><w:r><w:t>guide</w:t></w:r></w:rt><w:rubyBase><w:r><w:t>漢字</w:t></w:r></w:rubyBase></w:ruby></w:r></w:p>"#,
        r#"<w:p/><w:p><w:r><w:delText>gone</w:delText><w:t>last</w:t></w:r></w:p>"#,
    );
    let text = docx(&docx_of(body)).unwrap();
    assert_eq!(text, "Hello\tworld & ©\none\ntwo\nthree\n漢字\n\nlast\n");
}

#[test]
fn docx_errors_name_the_problem() {
    assert_eq!(
        docx(&docx_of("<w:p/>")).unwrap_err(),
        "DOCX contains no extractable text"
    );
    assert_eq!(
        docx(&zip_of(&[("other.xml", "<a/>")])).unwrap_err(),
        "Missing word/document.xml"
    );
    assert!(docx(b"not a zip")
        .unwrap_err()
        .starts_with("Not a valid DOCX: "));
}

const XLSX_WORKBOOK: &str = r#"<workbook xmlns:r="urn:r"><sheets>
<sheet name="Data" sheetId="1" r:id="rId1"/>
<sheet name="Secret" sheetId="2" state="hidden" r:id="rId2"/>
<sheet name="Blank" sheetId="3" r:id="rId3"/>
<sheet name="Gone" sheetId="5" r:id="rId5"/>
<sheet name="NoRel" sheetId="7" r:id="rId9"/>
<sheet name="VeryHidden" sheetId="8" state="veryHidden" r:id="rId1"/>
<sheet sheetId="6" r:id="rId6"/>
</sheets></workbook>"#;

const XLSX_RELS: &str = r#"<Relationships>
<Relationship Id="rId1" Target="worksheets/sheet1.xml"/>
<Relationship Id="rId2" Target="worksheets/sheet2.xml"/>
<Relationship Id="rId3" Target="/xl/worksheets/sheet3.xml"/>
<Relationship Id="rId5" Target="worksheets/missing.xml"/>
<Relationship Id="rId6" Target="worksheets/../worksheets/./sheet6.xml"/>
</Relationships>"#;

const XLSX_SHARED: &str = r#"<sst><si><t>alpha</t></si><si><r><t>be</t></r><r><t>ta</t></r><rPh><t>ignored</t></rPh></si></sst>"#;

const XLSX_SHEET1: &str = r#"<worksheet><sheetData>
<row r="1"><c r="A1" t="s"><v>0</v></c><c r="C1" t="s"><v>1</v></c><c r="B1"><v>42</v></c></row>
<row r="2"><c t="b"><v>1</v></c><c t="b"><v>true</v></c><c t="b"><v>0</v></c><c t="e"><v></v></c><c t="e"><v>#DIV/0!</v></c><c t="inlineStr"><is><r><t>in</t></r><t>line</t><rPh><t>no</t></rPh></is></c><c t="s"><v>99</v></c><c t="s"><v>x</v></c></row>
<row r="3"><c r="IW3"><v>too far</v></c><c r="C3"><f>SUM(A1)</f><v>7</v></c></row>
<row r="4"><c r="A4"><v> </v></c></row>
<row r="5"/>
</sheetData></worksheet>"#;

fn xlsx_fixture(shared: Option<&str>) -> Vec<u8> {
    let mut members = vec![
        ("xl/workbook.xml", XLSX_WORKBOOK),
        ("xl/_rels/workbook.xml.rels", XLSX_RELS),
        ("xl/worksheets/sheet1.xml", XLSX_SHEET1),
        ("xl/worksheets/sheet2.xml", "<worksheet><sheetData><row><c t=\"inlineStr\"><is><t>secret</t></is></c></row></sheetData></worksheet>"),
        ("xl/worksheets/sheet3.xml", "<worksheet><sheetData/></worksheet>"),
        ("xl/worksheets/sheet6.xml", "<worksheet><sheetData><row><c><v>six</v></c><c><v>6</v></c></row></sheetData></worksheet>"),
    ];
    members.extend(shared.map(|xml| ("xl/sharedStrings.xml", xml)));
    zip_of(&members)
}

#[test]
fn xlsx_renders_visible_sheets_as_tab_separated_rows() {
    let text = xlsx(&xlsx_fixture(Some(XLSX_SHARED))).unwrap();
    let expected = [
        "# ── Sheet: Data ──",
        "alpha\t42\tbeta",
        "TRUE\tTRUE\tFALSE\t#ERROR\t#DIV/0!\tinline\t\t",
        "\t\t7",
        "",
        "# ── Sheet: Blank ──",
        "(empty)",
        "",
        "# ── Sheet: Sheet ──",
        "six\t6",
    ];
    assert_eq!(text, format!("{}\n", expected.join("\n")));
    assert!(!text.contains("secret"));
}

#[test]
fn xlsx_without_shared_strings_leaves_those_cells_empty() {
    let text = xlsx(&xlsx_fixture(None)).unwrap();
    assert!(text.contains("\n\t42\t\n"), "{text}");
    let bad_shared = xlsx(&xlsx_fixture(Some("<sst><si><t>x</t></sst>"))).unwrap_err();
    assert!(
        bad_shared.starts_with("Malformed XML in xl/sharedStrings.xml"),
        "{bad_shared}"
    );
}

#[test]
fn xlsx_errors_name_the_problem() {
    let workbook =
        r#"<workbook><sheets><sheet name="H" state="hidden" r:id="rId1"/></sheets></workbook>"#;
    let hidden = zip_of(&[("xl/workbook.xml", workbook)]);
    assert_eq!(
        xlsx(&hidden).unwrap_err(),
        "XLSX has no visible sheets with content"
    );
    let missing = zip_of(&[("xl/sharedStrings.xml", XLSX_SHARED)]);
    assert_eq!(xlsx(&missing).unwrap_err(), "Missing xl/workbook.xml");
    let broken = zip_of(&[("xl/workbook.xml", "<workbook>")]);
    assert!(xlsx(&broken)
        .unwrap_err()
        .starts_with("Malformed XML in xl/workbook.xml"));
    let broken_sheet = zip_of(&[
        (
            "xl/workbook.xml",
            r#"<workbook xmlns:r="urn:r"><sheets><sheet name="Broken" sheetId="4" r:id="rId4"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<Relationships><Relationship Id="rId4" Target="xl/worksheets/sheet4.xml"/></Relationships>"#,
        ),
        (
            "xl/worksheets/sheet4.xml",
            "<worksheet><sheetData><row></sheetData></worksheet>",
        ),
    ]);
    assert!(xlsx(&broken_sheet)
        .unwrap_err()
        .starts_with("Malformed XML in xl/worksheets/sheet4.xml"));
}

#[test]
fn sheets_stop_at_the_row_and_column_limits() {
    let row = "<row><c><v>r</v></c></row>";
    let xml = format!(
        "<worksheet>{}</worksheet>",
        row.repeat(MAX_ROWS_PER_SHEET + 2)
    );
    let rows = sheet_rows(xml.as_bytes(), "s", &[], &mut Budget::default()).unwrap();
    assert_eq!(rows.len(), MAX_ROWS_PER_SHEET);

    let edge =
        r#"<worksheet><row><c r="IV1"><v>last</v></c><c r="IW1"><v>over</v></c></row></worksheet>"#;
    let rows = sheet_rows(edge.as_bytes(), "s", &[], &mut Budget::default()).unwrap();
    assert_eq!(rows, vec![format!("{}last", "\t".repeat(MAX_COLS - 1))]);
}

#[test]
fn column_letters_count_in_bijective_base_26() {
    for (reference, index) in [
        ("A1", 0),
        ("Z9", 25),
        ("AA1", 26),
        ("ab7", 27),
        ("IV1", 255),
        ("7", 0),
    ] {
        assert_eq!(column_index(reference), index, "{reference}");
    }
    assert_eq!(column_index(&"Z".repeat(40)), usize::MAX - 1);
}

#[test]
fn pptx_follows_the_presentation_order() {
    let presentation = r#"<p:presentation xmlns:p="urn:p" xmlns:r="urn:r"><p:sldIdLst>
<p:sldId id="256" r:id="rId3"/><p:sldId id="257" r:id="rId2"/><p:sldId id="258" r:id="rId9"/><p:sldId id="259" r:id="rId4"/>
</p:sldIdLst></p:presentation>"#;
    let rels = r#"<Relationships><Relationship Id="rId2" Target="slides/slide1.xml"/><Relationship Id="rId3" Target="slides/slide2.xml"/><Relationship Id="rId4" Target="slides/missing.xml"/></Relationships>"#;
    let slide1 = r#"<p:sld xmlns:a="urn:a" xmlns:p="urn:p"><a:p><a:r><a:t>Title</a:t></a:r></a:p><a:p><a:pPr><a:tabLst><a:tab pos="1"/></a:tabLst></a:pPr><a:r><a:t>one</a:t></a:r><a:br/><a:r><a:t>two</a:t></a:r></a:p><a:p><a:r><a:t> </a:t></a:r></a:p></p:sld>"#;
    let slide2 = r#"<p:sld xmlns:a="urn:a" xmlns:p="urn:p"><a:p><a:r><a:t>Second file, first slide</a:t></a:r></a:p></p:sld>"#;
    let data = zip_of(&[
        ("ppt/presentation.xml", presentation),
        ("ppt/_rels/presentation.xml.rels", rels),
        ("ppt/slides/slide1.xml", slide1),
        ("ppt/slides/slide2.xml", slide2),
    ]);
    assert_eq!(
        pptx(&data).unwrap(),
        "# ── Slide 1 ──\nSecond file, first slide\n\n# ── Slide 2 ──\nTitle\none\ntwo\n"
    );
}

#[test]
fn pptx_errors_name_the_problem() {
    let presentation = r#"<p:presentation xmlns:r="urn:r"><p:sldId r:id="rId1"/></p:presentation>"#;
    let rels =
        r#"<Relationships><Relationship Id="rId1" Target="slides/slide1.xml"/></Relationships>"#;
    let broken = zip_of(&[
        ("ppt/presentation.xml", presentation),
        ("ppt/_rels/presentation.xml.rels", rels),
        ("ppt/slides/slide1.xml", "<p:sld><a:p></p:sld>"),
    ]);
    assert!(pptx(&broken)
        .unwrap_err()
        .starts_with("Malformed XML in ppt/slides/slide1.xml"));
    let empty = zip_of(&[("ppt/presentation.xml", "<p:presentation/>")]);
    assert_eq!(
        pptx(&empty).unwrap_err(),
        "PPTX contains no extractable text"
    );
    assert_eq!(
        pptx(&zip_of(&[("a", "b")])).unwrap_err(),
        "Missing ppt/presentation.xml"
    );
}

/// B2: one 1 MiB shared string is referenced by 200 rows of 256 cells, about
/// 50 GiB once each cell copies it.
#[test]
fn xlsx_shared_strings_stop_at_the_text_budget() {
    let shared = format!("<sst><si><t>{}</t></si></sst>", "s".repeat(1 << 20));
    let row = format!("<row>{}</row>", r#"<c t="s"><v>0</v></c>"#.repeat(MAX_COLS));
    let sheet = format!(
        "<worksheet><sheetData>{}</sheetData></worksheet>",
        row.repeat(200)
    );
    let book = zip_of(&[
        ("xl/workbook.xml", XLSX_WORKBOOK),
        ("xl/_rels/workbook.xml.rels", XLSX_RELS),
        ("xl/sharedStrings.xml", &shared),
        ("xl/worksheets/sheet1.xml", &sheet),
    ]);
    fails_at_the_text_budget(|| xlsx(&book));
    // A sheet read alone leaves out what its budget cannot pay for.
    let mut budget = Budget::default();
    let shared = vec!["s".repeat(MAX_TEXT_BYTES / 2 + 1)];
    let rows = sheet_rows(row.as_bytes(), "s", &shared, &mut budget).unwrap();
    assert_eq!(rows[0].len(), shared[0].len() + MAX_COLS - 1);
    assert!(budget.charge(0).is_err());
}

#[test]
fn ooxml_xlsx_phonetic_bounds_and_joined_newline_budget() {
    // Shared strings and inline strings ignore text outside <t> and inside <rPh>,
    // then resume collecting text in subsequent <t> elements after </rPh>.
    let shared = "<sst><si>stray<t>a</t>mid<rPh><t>furi</t></rPh><t>b</t>end</si></sst>";
    let sheet = "<worksheet><sheetData><row>\
        <c r=\"A1\" t=\"s\"><v>0</v></c>\
        <c r=\"B1\" t=\"inlineStr\"><is>pre<t>x</t>gap<rPh><t>skip</t></rPh><t>y</t>post</is></c>\
        </row></sheetData></worksheet>";
    let book = zip_of(&[
        ("xl/workbook.xml", XLSX_WORKBOOK),
        ("xl/_rels/workbook.xml.rels", XLSX_RELS),
        ("xl/sharedStrings.xml", shared),
        ("xl/worksheets/sheet1.xml", sheet),
    ]);
    assert_eq!(xlsx(&book).unwrap(), "# ── Sheet: Data ──\nab\txy\n");

    // A <br/> inside skipped <pPr> must not emit a newline.
    let doc = docx_of("<w:p><w:pPr><w:br/></w:pPr><w:r><w:t>ok</w:t></w:r></w:p>");
    assert_eq!(docx(&doc).unwrap(), "ok\n");

    // `joined` charges 1 byte per line for the joining newline (`line.len() + 1`).
    let mut budget = Budget::default();
    budget.charge(MAX_TEXT_BYTES - 3).unwrap();
    assert!(
        crate::tools::doc_extract::joined(vec!["a".into(), "b".into()], "empty", &mut budget)
            .is_err()
    );
}
