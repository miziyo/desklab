//! PowerPoint viewer (item 62): a `.pptx` is shown as its slides in the file viewer, almost as
//! PowerPoint draws it, and the user picks elements or areas to ask the agent to change.
//!
//! - The look: LibreOffice turns the file into a PDF once per version (cached by path, size and
//!   time); the page draws it with pdf.js (vendored, Apache-2.0). LibreOffice runs with its own
//!   profile so a LibreOffice the user has open does not block it.
//! - The elements: read from the file's XML. Each has its standard id (`p:cNvPr id`, the same as
//!   python-pptx's `shape_id`), name, kind, text and box in EMU. Placeholders without their own
//!   box take it from the slide layout, then the master.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::AppState;

/// pdf.js 4.10.38 (npm pdfjs-dist, Apache-2.0), served at /vendor/.
pub const PDFJS: &[u8] = include_bytes!("../web/vendor/pdf.min.mjs");
pub const PDFJS_WORKER: &[u8] = include_bytes!("../web/vendor/pdf.worker.min.mjs");

const CONVERT_TIMEOUT: Duration = Duration::from_secs(180);
const TEXT_MAX: usize = 300;
/// Files bigger than this are not opened as slides.
pub const SLIDES_MAX: u64 = 200 << 20;

/// One conversion at a time: LibreOffice's profile does not allow two.
static CONVERT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// ---------------------------------------------------------------------------------------------
// A small XML tree

#[derive(Debug, Default, Clone)]
struct Node {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<Node>,
    text: String,
}

impl Node {
    fn attr(&self, key: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
    fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }
    /// The first descendant with this name (depth first).
    fn find(&self, name: &str) -> Option<&Node> {
        for c in &self.children {
            if c.name == name {
                return Some(c);
            }
            if let Some(f) = c.find(name) {
                return Some(f);
            }
        }
        None
    }
    fn num(&self, key: &str) -> Option<i64> {
        self.attr(key).and_then(|v| v.parse().ok())
    }
}

fn parse(xml: &str) -> Result<Node, String> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut stack: Vec<Node> = vec![Node::default()];
    let open = |e: &quick_xml::events::BytesStart| -> Node {
        let name = e.name().as_ref().to_owned();
        let attrs = e
            .attributes()
            .flatten()
            .map(|a| (a.key.as_ref().to_owned(), a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map(|v| v.into_owned()).unwrap_or_default()))
            .collect();
        Node { name, attrs, ..Default::default() }
    };
    loop {
        match reader.read_event().map_err(|e| format!("XML: {e}"))? {
            Event::Start(e) => stack.push(open(&e)),
            Event::Empty(e) => {
                let n = open(&e);
                if let Some(top) = stack.last_mut() {
                    top.children.push(n);
                }
            }
            Event::End(_) => {
                let n = stack.pop().ok_or("XML: unbalanced")?;
                stack.last_mut().ok_or("XML: unbalanced")?.children.push(n);
            }
            Event::Text(t) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&t.xml10_content());
                }
            }
            Event::CData(t) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(t.as_ref());
                }
            }
            Event::GeneralRef(r) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&entity(&r.into_inner()));
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    let mut root = stack.pop().ok_or("XML: empty")?;
    root.children.pop().ok_or_else(|| "XML: no root".into())
}

fn entity(name: &str) -> String {
    match name {
        "amp" => "&".into(),
        "lt" => "<".into(),
        "gt" => ">".into(),
        "quot" => "\"".into(),
        "apos" => "'".into(),
        n => {
            let code = n.strip_prefix("#x").and_then(|h| u32::from_str_radix(h, 16).ok()).or_else(|| n.strip_prefix('#').and_then(|d| d.parse().ok()));
            code.and_then(char::from_u32).map(String::from).unwrap_or_default()
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Reading a .pptx

struct Package {
    zip: zip::ZipArchive<std::io::Cursor<Vec<u8>>>,
}

impl Package {
    fn open(path: &Path) -> Result<Package, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("파일을 읽지 못했습니다: {e}"))?;
        let zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|_| "PowerPoint(.pptx) 파일이 아닙니다".to_owned())?;
        Ok(Package { zip })
    }
    fn xml(&mut self, part: &str) -> Option<Node> {
        let mut f = self.zip.by_name(part).ok()?;
        let mut s = String::new();
        f.read_to_string(&mut s).ok()?;
        parse(&s).ok()
    }
    /// Relationship id → target part, for a part ("ppt/slides/slide1.xml").
    fn rels(&mut self, part: &str) -> HashMap<String, (String, String)> {
        let (dir, file) = part.rsplit_once('/').unwrap_or(("", part));
        let mut out = HashMap::new();
        if let Some(r) = self.xml(&format!("{dir}/_rels/{file}.rels")) {
            for c in r.children.iter().filter(|c| c.name == "Relationship") {
                if let (Some(id), Some(target)) = (c.attr("Id"), c.attr("Target")) {
                    out.insert(id.to_owned(), (join_part(dir, target), c.attr("Type").unwrap_or("").to_owned()));
                }
            }
        }
        out
    }
}

/// "ppt/slides" + "../slideLayouts/slideLayout2.xml" → "ppt/slideLayouts/slideLayout2.xml".
fn join_part(dir: &str, target: &str) -> String {
    if let Some(abs) = target.strip_prefix('/') {
        return abs.to_owned();
    }
    let mut parts: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
    for seg in target.split('/') {
        match seg {
            ".." => {
                parts.pop();
            }
            "." | "" => {}
            s => parts.push(s),
        }
    }
    parts.join("/")
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    x: i64,
    y: i64,
    w: i64,
    h: i64,
}

/// A group's child coordinates mapped to the slide.
#[derive(Clone, Copy)]
struct Xform {
    ox: f64,
    oy: f64,
    sx: f64,
    sy: f64,
}

impl Xform {
    const ID: Xform = Xform { ox: 0.0, oy: 0.0, sx: 1.0, sy: 1.0 };
    fn apply(&self, r: Rect) -> Rect {
        Rect {
            x: (self.ox + r.x as f64 * self.sx).round() as i64,
            y: (self.oy + r.y as f64 * self.sy).round() as i64,
            w: (r.w as f64 * self.sx).round() as i64,
            h: (r.h as f64 * self.sy).round() as i64,
        }
    }
}

fn xfrm_rect(x: &Node) -> Option<Rect> {
    let off = x.child("a:off")?;
    let ext = x.child("a:ext")?;
    Some(Rect { x: off.num("x")?, y: off.num("y")?, w: ext.num("cx")?, h: ext.num("cy")? })
}

/// The box of a shape element (sp, pic, cxnSp: spPr/xfrm; graphicFrame: p:xfrm; grpSp: grpSpPr/xfrm).
fn own_rect(el: &Node) -> Option<Rect> {
    let x = match el.name.as_str() {
        "p:graphicFrame" => el.child("p:xfrm"),
        "p:grpSp" => el.child("p:grpSpPr").and_then(|p| p.child("a:xfrm")),
        _ => el.child("p:spPr").and_then(|p| p.child("a:xfrm")),
    }?;
    xfrm_rect(x)
}

/// (type, idx) of a placeholder, when the element is one.
fn placeholder(el: &Node) -> Option<(String, Option<String>)> {
    let nv = el.children.iter().find(|c| c.name.starts_with("p:nv"))?;
    let ph = nv.child("p:nvPr")?.child("p:ph")?;
    Some((ph.attr("type").unwrap_or("body").to_owned(), ph.attr("idx").map(str::to_owned)))
}

/// Placeholder boxes of a layout or master: by idx and by type.
#[derive(Default)]
struct PhBoxes {
    by_idx: HashMap<String, Rect>,
    by_type: HashMap<String, Rect>,
}

fn ph_boxes(tree: Option<&Node>) -> PhBoxes {
    let mut out = PhBoxes::default();
    let Some(sp_tree) = tree.and_then(|t| t.find("p:spTree")) else { return out };
    for el in &sp_tree.children {
        if let (Some((ty, idx)), Some(r)) = (placeholder(el), own_rect(el)) {
            if let Some(i) = idx {
                out.by_idx.entry(i).or_insert(r);
            }
            out.by_type.entry(ty).or_insert(r);
        }
    }
    out
}

/// The master's name for a placeholder type (a title is a title, everything else is a body).
fn master_type(ty: &str) -> &str {
    match ty {
        "title" | "ctrTitle" => "title",
        "dt" | "ftr" | "sldNum" => ty,
        _ => "body",
    }
}

fn inherited(ph: &(String, Option<String>), layout: &PhBoxes, master: &PhBoxes) -> Option<Rect> {
    let (ty, idx) = ph;
    idx.as_ref().and_then(|i| layout.by_idx.get(i)).or_else(|| layout.by_type.get(ty)).or_else(|| master.by_type.get(master_type(ty))).copied()
}

/// All text of an element, paragraphs on their own lines.
fn text_of(el: &Node) -> String {
    fn walk(n: &Node, out: &mut String) {
        match n.name.as_str() {
            "a:t" => out.push_str(&n.text),
            "a:br" => out.push('\n'),
            _ => {
                for c in &n.children {
                    walk(c, out);
                }
                if (n.name == "a:p" || n.name == "a:tc") && !out.ends_with('\n') && !out.is_empty() {
                    out.push(if n.name == "a:tc" { '\t' } else { '\n' });
                }
            }
        }
    }
    let mut s = String::new();
    walk(el, &mut s);
    let s = s.trim().to_owned();
    if s.chars().count() > TEXT_MAX { format!("{}…", s.chars().take(TEXT_MAX).collect::<String>()) } else { s }
}

fn kind_of(el: &Node) -> &'static str {
    match el.name.as_str() {
        "p:pic" => "picture",
        "p:cxnSp" => "line",
        "p:grpSp" => "group",
        "p:graphicFrame" => {
            if el.find("a:tbl").is_some() {
                "table"
            } else if el.find("c:chart").is_some() {
                "chart"
            } else {
                "object"
            }
        }
        _ => {
            if let Some((ty, _)) = placeholder(el) {
                if ty == "title" || ty == "ctrTitle" {
                    return "title";
                }
            }
            if el.find("p:txBody").is_some_and(|b| b.find("a:t").is_some()) { "text" } else { "shape" }
        }
    }
}

fn shapes_of(sp_tree: &Node, xf: Xform, layout: &PhBoxes, master: &PhBoxes, out: &mut Vec<Value>) {
    for el in &sp_tree.children {
        if !matches!(el.name.as_str(), "p:sp" | "p:pic" | "p:graphicFrame" | "p:cxnSp" | "p:grpSp") {
            continue;
        }
        let Some(nv) = el.children.iter().find(|c| c.name.starts_with("p:nv")) else { continue };
        let Some(c_nv) = nv.child("p:cNvPr") else { continue };
        let rect = own_rect(el).or_else(|| placeholder(el).and_then(|ph| inherited(&ph, layout, master)));
        let Some(r) = rect.map(|r| xf.apply(r)) else { continue };
        let mut s = json!({
            "id": c_nv.num("id").unwrap_or(0),
            "name": c_nv.attr("name").unwrap_or(""),
            "kind": kind_of(el),
            "x": r.x, "y": r.y, "w": r.w, "h": r.h,
        });
        let t = text_of(el);
        if !t.is_empty() {
            s["text"] = json!(t);
        }
        out.push(s);
        if el.name == "p:grpSp" {
            // Children are in the group's own coordinates (chOff/chExt) scaled into its box.
            let gx = el.child("p:grpSpPr").and_then(|p| p.child("a:xfrm"));
            let child_xf = gx
                .and_then(|g| {
                    let off = xfrm_rect(g)?;
                    let ch_off = g.child("a:chOff")?;
                    let ch_ext = g.child("a:chExt")?;
                    let (cx, cy, cw, chh) = (ch_off.num("x")? as f64, ch_off.num("y")? as f64, ch_ext.num("cx")? as f64, ch_ext.num("cy")? as f64);
                    let (sx, sy) = (if cw > 0.0 { off.w as f64 / cw } else { 1.0 }, if chh > 0.0 { off.h as f64 / chh } else { 1.0 });
                    let local = Xform { ox: off.x as f64 - cx * sx, oy: off.y as f64 - cy * sy, sx, sy };
                    Some(Xform { ox: xf.ox + local.ox * xf.sx, oy: xf.oy + local.oy * xf.sy, sx: xf.sx * local.sx, sy: xf.sy * local.sy })
                })
                .unwrap_or(xf);
            shapes_of(el, child_xf, layout, master, out);
        }
    }
}

/// The slides of a .pptx: size (EMU) and, per slide, its elements.
pub fn read(path: &Path) -> Result<Value, String> {
    let mut pkg = Package::open(path)?;
    let pres = pkg.xml("ppt/presentation.xml").ok_or("PowerPoint(.pptx) 파일이 아닙니다 (presentation.xml 없음)")?;
    let size = pres.child("p:sldSz");
    let (cx, cy) = (size.and_then(|s| s.num("cx")).unwrap_or(9_144_000), size.and_then(|s| s.num("cy")).unwrap_or(6_858_000));
    let rels = pkg.rels("ppt/presentation.xml");
    let ids: Vec<String> = pres.child("p:sldIdLst").map(|l| l.children.iter().filter_map(|c| c.attr("r:id").map(str::to_owned)).collect()).unwrap_or_default();
    let mut slides = Vec::new();
    for (n, rid) in ids.iter().enumerate() {
        let Some((part, _)) = rels.get(rid).cloned() else { continue };
        let Some(slide) = pkg.xml(&part) else { continue };
        let srels = pkg.rels(&part);
        let layout_part = srels.values().find(|(_, t)| t.ends_with("/slideLayout")).map(|(p, _)| p.clone());
        let layout = layout_part.as_deref().and_then(|p| pkg.xml(p));
        let master = layout_part.as_deref().map(|p| pkg.rels(p)).and_then(|r| r.values().find(|(_, t)| t.ends_with("/slideMaster")).map(|(p, _)| p.clone())).and_then(|p| pkg.xml(&p));
        let (lb, mb) = (ph_boxes(layout.as_ref()), ph_boxes(master.as_ref()));
        let mut shapes = Vec::new();
        if let Some(tree) = slide.find("p:spTree") {
            shapes_of(tree, Xform::ID, &lb, &mb, &mut shapes);
        }
        slides.push(json!({
            "n": n + 1,
            "part": part,
            "hidden": slide.attr("show") == Some("0"),
            "shapes": shapes,
        }));
    }
    Ok(json!({ "cx": cx, "cy": cy, "slides": slides }))
}

// ---------------------------------------------------------------------------------------------
// LibreOffice

/// LibreOffice's command line program, if installed.
pub fn soffice() -> Option<PathBuf> {
    let mut cands: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        for base in [std::env::var("ProgramFiles").ok(), std::env::var("ProgramFiles(x86)").ok(), Some(r"C:\Program Files".into())].into_iter().flatten() {
            cands.push(Path::new(&base).join(r"LibreOffice\program\soffice.com"));
        }
    } else if cfg!(target_os = "macos") {
        cands.push("/Applications/LibreOffice.app/Contents/MacOS/soffice".into());
    } else {
        cands.extend(["/usr/bin/soffice", "/usr/bin/libreoffice", "/usr/local/bin/soffice", "/snap/bin/libreoffice", "/opt/libreoffice/program/soffice"].map(PathBuf::from));
    }
    if let Some(p) = cands.into_iter().find(|p| p.is_file()) {
        return Some(p);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).flat_map(|d| ["soffice", "soffice.com", "soffice.exe", "libreoffice"].map(|n| d.join(n))).find(|p| p.is_file())
}

fn cache_key(path: &Path) -> String {
    use sha2::Digest;
    let m = std::fs::metadata(path).ok();
    let size = m.as_ref().map(|m| m.len()).unwrap_or(0);
    let mtime = m.and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0);
    let d = sha2::Sha256::digest(format!("{}|{size}|{mtime}", path.to_string_lossy()).as_bytes());
    d.iter().take(12).map(|b| format!("{b:02x}")).collect()
}

/// The PDF of a .pptx, made once per version of the file.
pub async fn pdf(state: &Arc<AppState>, path: &Path) -> Result<PathBuf, String> {
    let dir = state.data_dir.join("slides-cache");
    let key = cache_key(path);
    let out = dir.join(format!("{key}.pdf"));
    if out.is_file() {
        return Ok(out);
    }
    let soffice = soffice().ok_or("LibreOffice가 없어 슬라이드를 그리지 못합니다. LibreOffice를 설치하면 PowerPoint와 거의 같은 모양으로 보입니다.")?;
    let _one = CONVERT.lock().await;
    if out.is_file() {
        return Ok(out);
    }
    let work = dir.join(format!("work-{key}"));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| format!("임시 폴더를 만들지 못했습니다: {e}"))?;
    // A copy with a plain name: LibreOffice names the PDF after it.
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_else(|| "pptx".into());
    let src = work.join(format!("deck.{ext}"));
    std::fs::copy(path, &src).map_err(|e| format!("파일을 복사하지 못했습니다: {e}"))?;
    let profile = state.data_dir.join("libreoffice-profile");
    let profile_url = format!("file:///{}", profile.to_string_lossy().replace('\\', "/").trim_start_matches('/'));
    let mut cmd = tokio::process::Command::new(&soffice);
    cmd.arg("--headless")
        .arg("--norestore")
        .arg("--nolockcheck")
        .arg(format!("-env:UserInstallation={profile_url}"))
        .arg("--convert-to")
        .arg("pdf")
        .arg("--outdir")
        .arg(&work)
        .arg(&src)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let child = cmd.spawn().map_err(|e| format!("LibreOffice를 실행하지 못했습니다: {e}"))?;
    let res = tokio::time::timeout(CONVERT_TIMEOUT, child.wait_with_output()).await;
    let made = work.join("deck.pdf");
    let result = match res {
        Err(_) => Err("LibreOffice가 3분 안에 끝나지 않았습니다".to_owned()),
        Ok(Err(e)) => Err(format!("LibreOffice 실행 오류: {e}")),
        Ok(Ok(o)) if !made.is_file() => Err(format!("LibreOffice가 PDF를 만들지 못했습니다: {}", super::cut_chars(String::from_utf8_lossy(&o.stderr).trim(), 300))),
        Ok(Ok(_)) => std::fs::rename(&made, &out).or_else(|_| std::fs::copy(&made, &out).map(|_| ())).map_err(|e| format!("PDF를 저장하지 못했습니다: {e}")),
    };
    let _ = std::fs::remove_dir_all(&work);
    result?;
    prune(&dir, 40);
    Ok(out)
}

/// Keep the newest `keep` PDFs in the cache.
fn prune(dir: &Path, keep: usize) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut pdfs: Vec<(std::time::SystemTime, PathBuf)> = rd
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "pdf"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    pdfs.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, p) in pdfs.into_iter().skip(keep) {
        let _ = std::fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real file, when LABDESK_TEST_PPTX names one (python-pptx placeholders have no box of
    /// their own: they come from the layout).
    #[test]
    fn reads_a_real_file() {
        let Ok(p) = std::env::var("LABDESK_TEST_PPTX") else { return };
        let v = read(Path::new(&p)).unwrap();
        println!("{}", serde_json::to_string_pretty(&v).unwrap());
        let slides = v["slides"].as_array().unwrap();
        assert!(!slides.is_empty());
        assert!(slides.iter().all(|s| s["shapes"].as_array().is_some_and(|a| !a.is_empty())));
    }

    #[test]
    fn parts_join() {
        assert_eq!(join_part("ppt/slides", "../slideLayouts/slideLayout2.xml"), "ppt/slideLayouts/slideLayout2.xml");
        assert_eq!(join_part("ppt", "slides/slide1.xml"), "ppt/slides/slide1.xml");
        assert_eq!(join_part("ppt", "/ppt/slides/slide1.xml"), "ppt/slides/slide1.xml");
    }

    #[test]
    fn xml_tree_and_text() {
        let n = parse(r#"<p:sp><p:nvSpPr><p:cNvPr id="4" name="T &amp; 1"/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>R &lt; 1 &#x3a9;</a:t></a:r></a:p><a:p><a:r><a:t>둘째</a:t></a:r></a:p></p:txBody></p:sp>"#).unwrap();
        assert_eq!(n.find("p:cNvPr").unwrap().attr("name"), Some("T & 1"));
        assert_eq!(text_of(&n), "R < 1 Ω\n둘째");
        assert_eq!(kind_of(&n), "title");
        assert_eq!(placeholder(&n), Some(("title".into(), None)));
    }

    #[test]
    fn group_children_map_to_the_slide() {
        let g = parse(r#"<p:spTree><p:grpSp><p:nvGrpSpPr><p:cNvPr id="10" name="G"/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x="1000" y="2000"/><a:ext cx="2000" cy="2000"/><a:chOff x="0" y="0"/><a:chExt cx="1000" cy="1000"/></a:xfrm></p:grpSpPr><p:sp><p:nvSpPr><p:cNvPr id="11" name="C"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="500" y="0"/><a:ext cx="500" cy="500"/></a:xfrm></p:spPr></p:sp></p:grpSp></p:spTree>"#).unwrap();
        let mut out = Vec::new();
        shapes_of(&g, Xform::ID, &PhBoxes::default(), &PhBoxes::default(), &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!((out[1]["id"].as_i64(), out[1]["x"].as_i64(), out[1]["y"].as_i64(), out[1]["w"].as_i64()), (Some(11), Some(2000), Some(2000), Some(1000)));
    }
}
