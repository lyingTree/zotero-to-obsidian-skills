//! arXiv/LaTeX source assistance. The TeX text is an independent evidence
//! source for equations, tables and bibliography; PDF pixels remain the
//! authority for visible layout and figure membership.
use anyhow::{anyhow,ensure,Context,Result};
use flate2::read::GzDecoder;
use regex::Regex;
use serde_json::{json,Value};
use std::{
    collections::{BTreeMap,BTreeSet},
    fs,
    io::{Cursor,Read},
    path::{Path,PathBuf},
    process::Command,
    sync::OnceLock,
};
use crate::{check_ledger,files};

#[path = "tex_objects.rs"]
mod objects;
pub(crate) use objects::redundant_correspondence;

const MAX_ARCHIVE:u64=64*1024*1024;
const MAX_MEMBER:u64=32*1024*1024;
const MAX_FILES:usize=4096;
const TEX_STYLE_EXT: &[&str] = &["sty", "cls", "clo", "cfg", "def", "fd", "ldf", "aux", "toc", "out"];
const TEXT_EXT:&[&str]=&["tex","ltx","bbl","bib"];
const MATH_ENVS:&[&str]=&["equation","equation*","align","align*","gather","gather*","multline","multline*","eqnarray","eqnarray*","displaymath","tikzcd"];
const TABLE_ENVS:&[&str]=&["table","table*","longtable","tabular","tabular*","tabularx","tabulary","array"];
const FIGURE_ENVS:&[&str]=&["figure","figure*","wrapfigure","subfigure","subfigure*"];

fn decode_tex_text(bytes:&[u8],name:&str)->Result<String>{
    Ok(crate::mojibake::decode_text_bytes(bytes,name)?.text)
}
fn gunzip_bounded(raw:&[u8])->Result<Vec<u8>>{
    let mut decoded=Vec::new();
    GzDecoder::new(Cursor::new(raw)).take(MAX_ARCHIVE.saturating_add(1)).read_to_end(&mut decoded)?;
    ensure!(decoded.len() as u64<=MAX_ARCHIVE,"Decompressed TeX archive exceeds size budget");
    Ok(decoded)
}

fn read_bound(source:&Path,expected:Option<&str>)->Result<(PathBuf,Vec<u8>,Value)>{
    let p=files::canonical(source)?;
    let before=check_ledger::bind_file(&p)?;
    if let Some(hash)=expected{ensure!(before["sha256"]==hash,"TeX source hash differs from the selected inventory");}
    ensure!(fs::metadata(&p)?.len()<=MAX_ARCHIVE,"TeX source exceeds size budget");
    let raw=fs::read(&p)?;
    ensure!(raw.len() as u64<=MAX_ARCHIVE&&files::digest(&raw)==before["sha256"],"TeX source changed during read");
    Ok((p,raw,before))
}
fn safe_name(name:&str)->Result<String>{
    let name=name.replace('\\',"/");
    let mut parts=vec![];
    for part in name.split('/'){
        ensure!(!part.is_empty()&&part!="."&&part!="..","Unsafe TeX archive member: {name}");
        parts.push(part);
    }
    ensure!(!name.starts_with('/')&&!name.contains(':'),"Absolute TeX archive member: {name}");
    Ok(parts.join("/"))
}
fn text_extension(name:&str)->bool{
    name.rsplit_once('.').is_some_and(|(_,e)| {
        let ext = e.to_ascii_lowercase();
        TEXT_EXT.contains(&ext.as_str()) || TEX_STYLE_EXT.contains(&ext.as_str())
    })
}
fn zip_files(raw:&[u8])->Result<BTreeMap<String,String>>{
    let mut archive=zip::ZipArchive::new(Cursor::new(raw)).context("Read arXiv ZIP source")?;
    ensure!(archive.len()<=MAX_FILES,"TeX archive exceeds file-count budget");
    // ZipArchive indexes by name and may hide literal duplicate members.
    let mut cursor = usize::try_from(archive.central_directory_start())?;
    let mut count = 0;
    while raw.get(cursor..).is_some_and(|tail| tail.starts_with(b"PK\x01\x02")) {
        let header = raw[cursor..].get(..46).context("Truncated ZIP directory entry")?;
        let extra_length: usize = [28, 30, 32].into_iter()
            .map(|start| usize::from(u16::from_le_bytes([header[start], header[start + 1]]))).sum();
        cursor += 46 + extra_length;
        count += 1;
        ensure!(cursor <= raw.len() && count <= MAX_FILES, "Invalid ZIP directory bounds");
    }
    ensure!(count == archive.len(), "Duplicate or inconsistent TeX ZIP directory entries");
    let mut out=BTreeMap::new();
    for i in 0..archive.len(){
        let mut f=archive.by_index(i)?;
        if f.is_dir()||!text_extension(f.name()){continue;}
        let name=safe_name(f.name())?;
        ensure!(f.size()<=MAX_MEMBER,"TeX archive member exceeds size budget: {name}");
        let mut bytes=Vec::with_capacity(f.size() as usize);
        f.read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64<=MAX_MEMBER,"TeX archive member exceeds size budget: {name}");
        let text=decode_tex_text(&bytes,&name)?;
        ensure!(!out.contains_key(&name), "Duplicate TeX archive member: {name}");
        out.insert(name,text);
    }
    Ok(out)
}
fn octal(bytes:&[u8])->Result<u64>{
    let text=String::from_utf8_lossy(bytes).trim_matches(['\0',' ']).trim().to_owned();
    if text.is_empty(){return Ok(0);}
    let digits=text.trim_start_matches('0');
    if digits.is_empty(){return Ok(0);}
    u64::from_str_radix(digits,8).map_err(|_|anyhow!("Invalid tar size field"))
}
fn tar_files(raw:&[u8])->Result<BTreeMap<String,String>>{
    let mut out=BTreeMap::new();
    let mut at=0usize;
    while at+512<=raw.len(){
        let header=&raw[at..at+512];
        if header.iter().all(|b|*b==0){break;}
        let name=String::from_utf8_lossy(&header[0..100]).trim_matches('\0').trim().to_owned();
        let prefix=String::from_utf8_lossy(&header[345..500]).trim_matches('\0').trim().to_owned();
        let size=usize::try_from(octal(&header[124..136])?)?;
        let kind=header[156];
        let data_start=at+512;
        ensure!(data_start.checked_add(size).is_some_and(|n|n<=raw.len()),"Truncated tar archive");
        let data=&raw[data_start..data_start+size];
        at=data_start+size.div_ceil(512)*512;
        if !matches!(kind,0|b'0'){continue;}
        let full=if prefix.is_empty(){name}else{format!("{prefix}/{name}")};
        if !text_extension(&full){continue;}
        let full=safe_name(&full)?;
        ensure!(out.len()<MAX_FILES,"TeX archive exceeds file-count budget");
        let text=decode_tex_text(data,&full)?;
        ensure!(!out.contains_key(&full), "Duplicate TeX archive member: {full}");
        out.insert(full,text);
    }
    Ok(out)
}
fn looks_like_tar(raw:&[u8])->bool{
    raw.len()>=512 && (&raw[257..262]==b"ustar" || tar_files(raw).is_ok_and(|m|!m.is_empty()))
}
fn source_files(name:&str,raw:&[u8])->Result<BTreeMap<String,String>>{
    ensure!(raw.len() as u64<=MAX_ARCHIVE,"TeX source exceeds size budget");
    let head=String::from_utf8_lossy(&raw[..raw.len().min(64)]).trim_start().to_ascii_lowercase();
    ensure!(!raw.starts_with(b"%PDF-")&&!head.starts_with("<!doctype")&&!head.starts_with("<html"),
        "File is PDF or HTML rather than TeX source");
    let lower=name.to_ascii_lowercase();
    if raw.starts_with(b"PK\x03\x04")||lower.ends_with(".zip"){return zip_files(raw);}
    if raw.starts_with(&[0x1f,0x8b])||lower.ends_with(".tar.gz")||lower.ends_with(".tgz")||lower.ends_with(".gz"){
        let decoded=gunzip_bounded(raw)?;
        if lower.ends_with(".tar.gz")||lower.ends_with(".tgz")||looks_like_tar(&decoded){
            return tar_files(&decoded);
        }
        let stem=name.strip_suffix(".gz").unwrap_or("main.tex");
        let tex_name=if stem.to_ascii_lowercase().ends_with(".tex")||stem.to_ascii_lowercase().ends_with(".ltx"){
            safe_name(stem)?
        }else{"main.tex".to_owned()};
        return Ok(BTreeMap::from([(tex_name,decode_tex_text(&decoded,stem)?)]));
    }
    if lower.ends_with(".tar")||looks_like_tar(raw){return tar_files(raw);}
    if lower.ends_with(".tex")||lower.ends_with(".ltx")||head.contains("\\documentclass")||head.contains("\\begin{"){
        let text=decode_tex_text(raw,name)?;
        return Ok(BTreeMap::from([(safe_name(name)?,text)]));
    }
    Err(anyhow!("Unsupported arXiv/TeX source format; use .tex, .zip, .tar, .tar.gz or .gz"))
}
fn main_file(files:&BTreeMap<String,String>)->Result<String>{
    let candidates:Vec<_>=files.iter().filter(|(_,v)|v.contains("\\documentclass")).map(|(k,_)|k).collect();
    if let Some(name)=candidates.iter().min_by_key(|n|n.len()){return Ok((**name).clone());}
    files.iter().filter(|(k,_)|k.to_ascii_lowercase().ends_with(".tex"))
        .max_by_key(|(_,v)|v.len()).map(|(k,_)|k.clone())
        .context("TeX archive contains no .tex file")
}
fn join_relative(base:&str,include:&str)->Option<String>{
    let include=include.replace('\\',"/");
    let mut parts:Vec<&str>=base.split('/').collect();parts.pop();
    for part in include.split('/'){
        match part{""|"."=>{},".."=>{parts.pop()?;},_=>parts.push(part)}
    }
    (!parts.is_empty()).then(||parts.join("/"))
}
fn expand_inputs(name:&str,text:&str,files:&BTreeMap<String,String>,seen:&mut BTreeSet<String>,depth:usize,include_bbl:bool)->Result<String>{
    ensure!(depth<=12,"TeX input nesting exceeds depth budget");
    if !seen.insert(name.to_owned()){return Ok(String::new());}
    let bbl_files:Vec<&String>=files.keys().filter(|k|k.to_ascii_lowercase().ends_with(".bbl")).collect();
    let main_bbl=name.rsplit_once('.').map(|(stem,_)|format!("{stem}.bbl"));
    let mut out=String::with_capacity(text.len());
    let active = scan_bibliography_commands(text, include_bbl);
    for (index, line) in text.lines().enumerate(){
        let bibliography = active.bibliography_positions.range((index, 0)..=(index, usize::MAX)).next();
        if let Some(arg)=include_bbl.then(|| bibliography.and_then(|(_, at)| command_arg(&line[*at..],"\\bibliography"))).flatten(){
            let mut candidates=Vec::new();
            for item in arg.split(',').map(str::trim).filter(|s|!s.is_empty()){
                if let Some(rel)=join_relative(name,&format!("{item}.bbl")){candidates.push(rel);}
            }
            if let Some(mb)=&main_bbl{candidates.push(mb.clone());}
            if bbl_files.len()==1{candidates.push(bbl_files[0].clone());}
            if let Some(resolved)=candidates.into_iter().find(|c|files.contains_key(c)&&!seen.contains(c)){
                out.push_str(line);
                out.push('\n');
                out.push_str(&expand_inputs(&resolved,&files[&resolved],files,seen,depth+1,include_bbl)?);
                out.push('\n');
                continue;
            }
        }
        let mut cursor=0usize;
        loop{
            let next=active.input_positions.range((index, cursor)..=(index, usize::MAX))
                .find_map(|(_, at)| ["\\input{","\\include{"].into_iter()
                    .find(|marker| line[*at..].starts_with(*marker)).map(|marker| (*at, marker)));
            let Some((at,marker))=next else{out.push_str(&line[cursor..]);break;};
            out.push_str(&line[cursor..at]);
            let rest=&line[at+marker.len()..];
            let Some(end)=rest.find('}') else{out.push_str(&line[at..]);break;};
            let target=rest[..end].trim();
            let Some(relative)=join_relative(name,target) else{out.push_str(&line[at..at+marker.len()+end+1]);cursor=at+marker.len()+end+1;continue;};
            let resolved=[relative.clone(),format!("{relative}.tex")].into_iter()
                .find(|candidate|files.contains_key(candidate));
            if let Some(resolved)=resolved{
                if include_bbl || !resolved.to_ascii_lowercase().ends_with(".bbl") {
                    out.push_str(&expand_inputs(&resolved,&files[&resolved],files,seen,depth+1,include_bbl)?);
                }
            }else{
                out.push_str(&line[at..at+marker.len()+end+1]);
            }
            cursor=at+marker.len()+end+1;
        }
        out.push('\n');
    }
    Ok(out)
}
fn strip_comment(line:&str)->String{
    let mut escaped=false;
    for (i,c) in line.char_indices(){
        if c=='%'&&!escaped{return line[..i].to_owned();}
        escaped=c=='\\'&&!escaped;
        if c!='\\'{escaped=false;}
    }
    line.to_owned()
}
fn env_name(line:&str,prefix:&str)->Option<String>{
    let at=line.match_indices(prefix).find(|(at, _)| !crate::syntax::escaped(line, *at))?.0+prefix.len();
    let rest=&line[at..];
    let end=rest.find('}')?;
    let name=rest[..end].trim();
    (!name.is_empty()&&name.chars().all(|c|c.is_ascii_alphanumeric()||matches!(c,'*'|'-')))
        .then(||name.to_owned())
}

fn mask_verb(line: &str) -> std::borrow::Cow<'_, str> {
    let mut masked = None;
    let mut cursor = 0;
    for (start, _) in line.match_indices("\\verb") {
        if start < cursor || crate::syntax::escaped(line, start) { continue; }
        let command = start + "\\verb".len();
        let starred = line[command..].starts_with('*');
        let delimiter_start = command + usize::from(starred);
        let Some(delimiter) = line[delimiter_start..].chars().next() else { continue };
        if delimiter.is_whitespace() || (!starred && delimiter.is_ascii_alphabetic()) { continue; }
        let content = delimiter_start + delimiter.len_utf8();
        let end = line[content..].find(delimiter).map_or(line.len(), |at| content + at + delimiter.len_utf8());
        let out = masked.get_or_insert_with(|| String::with_capacity(line.len()));
        out.push_str(&line[cursor..start]);
        out.extend(std::iter::repeat_n(' ', end - start));
        cursor = end;
    }
    if let Some(mut out) = masked {
        out.push_str(&line[cursor..]);
        std::borrow::Cow::Owned(out)
    } else {
        std::borrow::Cow::Borrowed(line)
    }
}
fn command_arg<'a>(line:&'a str,command:&str)->Option<&'a str>{
    let at=line.find(command)?+command.len();
    let mut rest=line[at..].trim_start();
    if rest.starts_with('['){
        let end=rest.find(']')?;
        rest=rest[end+1..].trim_start();
    }
    let rest=rest.strip_prefix('{')?;
    let end=rest.find('}')?;
    Some(rest[..end].trim())
}

/// Accept graphic-only floats. Every visible command must be accounted for
/// before replacing the source block with the corresponding PDF crop.
fn simple_math_or_array_declaration(line:&str) -> bool {
    static SIMPLE:OnceLock<Regex> = OnceLock::new();
    SIMPLE.get_or_init(|| Regex::new(r"^(?:\\newcommand\{\\[A-Z]\}\{\\mathbb\{[A-Z]\}\}|\\renewcommand\{\\arraystretch\}\{[0-9]+(?:\.[0-9]+)?\})$").unwrap()).is_match(line)
}

fn standard_preamble_line(line:&str) -> bool {
    static PREAMBLE:OnceLock<Regex> = OnceLock::new();
    PREAMBLE.get_or_init(|| Regex::new(r"^(?:\\(?:documentclass|usepackage)(?:\[[A-Za-z0-9,= .-]+\])?\{[A-Za-z0-9,-]+\}|\\theoremstyle\{[A-Za-z]+\}|\\newtheorem\{[A-Za-z]+\}(?:\[[A-Za-z]+\])?\{[A-Za-z ]+\}(?:\[[A-Za-z]+\])?)$").unwrap()).is_match(line)
        || simple_math_or_array_declaration(line)
}

fn preamble_package(preamble:&str, allowed:&[&str]) -> bool {
    preamble.lines().map(str::trim).filter(|line| line.starts_with(r"\usepackage"))
        .filter_map(|line|command_arg(line,r"\usepackage"))
        .any(|packages|packages.split(',').map(str::trim).any(|p|allowed.contains(&p)))
}

fn math_aliases(source:&str,controls:&Value) -> Value {
    static DECL: OnceLock<Regex> = OnceLock::new();
    let Some((preamble,body))=source.split_once(r"\begin{document}") else {return Value::Null};
    if !controls.as_array().is_some_and(|a| a.iter().any(|v|v=="mathbb"))
        || !preamble_package(preamble,&["amsfonts","amssymb"]) {return Value::Null;}
    let definition=DECL.get_or_init(||Regex::new(r"^\\newcommand\{\\([A-Z])\}\{\\mathbb\{([A-Z])\}\}$").unwrap());
    let mut aliases=BTreeMap::new();
    for line in preamble.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if !standard_preamble_line(line) {return Value::Null;}
        if let Some(hit)=definition.captures(line) {
            if aliases.insert(hit[1].to_owned(),hit[2].to_owned()).is_some() {return Value::Null;}
        }
    }
    static CHANGE:OnceLock<Regex>=OnceLock::new();
    let change=CHANGE.get_or_init(||Regex::new(r"\\(?:[A-Za-z@]*(?:command|Command|Declare|provide|alloc)[A-Za-z@]*|font|new[a-zA-Z@]+|futurelet|global|gdef|edef|xdef|def|let|countdef|dimendef|skipdef|toksdef|atopwithdelims|begingroup|endgroup)\b").unwrap());
    if body.lines().any(|s| change.is_match(s) && !(s.trim_start().starts_with(r"\renewcommand{\arraystretch}") && simple_math_or_array_declaration(s.trim()))) {
        return Value::Null;
    }
    json!(aliases)
}

fn standard_figure_numbering(source: &str, figures: usize) -> bool {
    static CONTROL: OnceLock<Regex> = OnceLock::new();
    static FLOAT: OnceLock<Regex> = OnceLock::new();
    let control = CONTROL.get_or_init(|| Regex::new(r"\\(?:[A-Za-z@]*(?:counter|figure|caption)[A-Za-z@]*|appendix|includeonly|numberwithin|ContinuedFloat|setkeys|[A-Za-z]*[Hh]ook[A-Za-z]*|AtBeginDocument|AtEndDocument|newfloat|DeclareFloatingEnvironment)\b").unwrap());
    let Some((before, body)) = source.split_once(r"\begin{document}") else { return false };
    if before.contains("figure") || before.contains("{caption}") || before.lines().map(str::trim).filter(|s| !s.is_empty())
        .any(|s| !standard_preamble_line(s)) { return false; }
    if body.lines().filter(|s| s.contains(r"\newcommand") || s.contains(r"\renewcommand") || s.contains(r"\providecommand"))
        .any(|s| !simple_math_or_array_declaration(s.trim())) { return false; }
    !control.find_iter(source).any(|m| m.as_str() != r"\caption")
        && FLOAT.get_or_init(|| Regex::new(r"\\begin\s*\{figure\*?\}").unwrap()).find_iter(body).count() == figures
}

pub(crate) struct FigureCaption {
    pub text: String,
    pub panels: Vec<String>,
    pub graphics: usize,
    pub label: Option<String>,
}

pub(crate) fn figure_captions(raw: &str) -> Option<FigureCaption> {
    let visible = raw.lines().map(strip_comment).collect::<Vec<_>>().join("\n");
    let mut rest = visible.trim();
    let mut stack = Vec::new();
    let mut caption = None;
    let mut panels = Vec::new();
    let mut graphics = 0;
    let mut outer_graphics = 0;
    let mut panel_graphics = 0;
    let mut panel_caption = None;
    let mut label = None;
    let mut closed = false;
    while !rest.is_empty() {
        if closed { return None; }
        let command = rest.strip_prefix('\\')?;
        let length = command.bytes().take_while(u8::is_ascii_alphabetic).count();
        let name = &command[..length];
        rest = command[length..].trim_start();
        match name {
            "begin" => {
                let (env, tail) = objects::group(rest)?;
                match (stack.as_slice(), env) {
                    ([], "figure" | "figure*") | (["figure" | "figure*"], "subfigure") => {}
                    _ => return None,
                }
                stack.push(env);
                rest = tail.trim_start();
                if rest.starts_with('[') {
                    rest = &rest[crate::syntax::balanced(rest, 0, '[', ']')?..];
                }
                if env == "subfigure" { rest = objects::group(rest)?.1; }
            }
            "end" => {
                let (env, tail) = objects::group(rest)?;
                if stack.pop() != Some(env) { return None; }
                if env == "subfigure" {
                    if panel_graphics != 1 { return None; }
                    panels.push(panel_caption.take()?);
                    panel_graphics = 0;
                }
                rest = tail;
                closed = stack.is_empty();
            }
            _ if stack.is_empty() => return None,
            "centering" | "hfill" => {}
            "caption" | "includegraphics" => {
                if rest.starts_with('[') {
                    rest = &rest[crate::syntax::balanced(rest, 0, '[', ']')?..];
                }
                let (value, tail) = objects::group(rest)?;
                if value.trim().is_empty() { return None; }
                rest = tail;
                if name == "includegraphics" {
                    graphics += 1;
                    if stack.len() == 2 { panel_graphics += 1; } else { outer_graphics += 1; }
                } else {
                    let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
                    if value.contains("<!--") || value.contains("-->") || value.contains("%%") { return None; }
                    let slot = if stack.len() == 2 { &mut panel_caption } else { &mut caption };
                    if slot.replace(value).is_some() { return None; }
                }
            }
            "label" => {
                let (key, tail) = objects::group(rest)?;
                if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || " :_-.".contains(c)) { return None; }
                if stack.len() == 1 && (caption.is_none() || label.replace(key.to_owned()).is_some()) { return None; }
                rest = tail;
            }
            _ => return None,
        }
        rest = rest.trim_start();
    }
    if !closed || graphics == 0 { return None; }
    if !(panels.is_empty() && outer_graphics == 1 || !panels.is_empty() && outer_graphics == 0 && panels.len() <= 26) { return None; }
    Some(FigureCaption { text: caption?, panels, graphics, label })
}
fn plain_text(latex:&str)->String{
    let mut out=String::new();let mut i=0usize;let bytes=latex.as_bytes();
    while i<bytes.len(){
        let c=latex[i..].chars().next().unwrap();
        if c=='\\'{
            let rest=&latex[i+1..];
            let name_len=rest.find(|c:char|!c.is_ascii_alphabetic()).unwrap_or(rest.len());
            let name=&rest[..name_len];
            i+=1+name_len;
            if name.is_empty(){continue;}
            if ["begin","end","label","cite","ref","eqref","includegraphics","bibliography","bibliographystyle"].contains(&name){
                if latex[i..].starts_with('{'){let end=latex[i+1..].find('}').map(|n|i+1+n).unwrap_or(i);i=end.saturating_add(1);}
                if name=="cite"||name=="ref"||name=="eqref"{out.push_str("[引用]");}
                continue;
            }
            if matches!(name,"frac"|"dfrac"|"tfrac"){continue;}
            if matches!(name,"alpha"|"beta"|"gamma"|"delta"|"pi"|"theta"|"lambda"|"sigma"|"mu"){out.push(c);continue;}
            if matches!(name,"times"|"cdot"){out.push('×');continue;}
            continue;
        }
        if matches!(c,'{'|'}'|'$'|'&'){i+=c.len_utf8();continue;}
        if c=='~'{out.push(' ');i+=1;continue;}
        out.push(c);i+=c.len_utf8();
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}
fn kind(env:&str,command:&str)->&'static str{
    if MATH_ENVS.contains(&env){return "equation";}
    if TABLE_ENVS.contains(&env){return "table";}
    if FIGURE_ENVS.contains(&env){return "figure";}
    if command.starts_with("\\section")||command.starts_with("\\subsection")||command.starts_with("\\subsubsection"){return "section";}
    if command.starts_with("\\bibitem"){return "reference";}
    "paragraph"
}
pub fn parse(name:&str,text:&str)->Result<Value>{
    let text=text.trim_start_matches('\u{feff}').replace("\r\n","\n").replace('\r',"\n");
    let mut blocks=Vec::new();let mut equations=Vec::new();let mut tables=Vec::new();let mut figures=Vec::new();
    let mut references=Vec::new();
    let mut labels=BTreeSet::new();let mut graphics=BTreeSet::new();
    let mut env:Option<(String,usize,String)>=None;let mut math_at:Option<(String,usize,String)>=None;
    let mut paragraph=String::new();let mut paragraph_start=1usize;
    let mut bib_entry:Option<(String,usize,String)>=None;
    let mut in_bib=false;
    let push=|kind:&str,body:&str,start:usize,end:usize,env_name:&str,blocks:&mut Vec<Value>|{
        let body=body.trim();
        if body.is_empty(){return;}
        let index=blocks.len()+1;
        blocks.push(json!({"id":format!("__SOURCE__-tex-b{index}"),"kind":kind,"order":index-1,"text":body,
            "plain_text":plain_text(body),"locator":{"part":name,"line_start":start,"line_end":end},"environment":env_name}));
    };
    let flush_bib=|bib:&mut Option<(String,usize,String)>,end_line:usize,blocks:&mut Vec<Value>,references:&mut Vec<Value>|{
        if let Some((key,start,body))=bib.take(){
            let trimmed=body.trim();
            if !trimmed.is_empty(){
                push("reference",trimmed,start,end_line,"bibitem",blocks);
                references.push(json!({"key":key,"line_start":start,"line_end":end_line,"raw":trimmed}));
            }
        }
    };
    let begin=text.find("\\begin{document}").map(|i|i+"\\begin{document}".len());
    let body_start=begin.unwrap_or(0);
    let body_end=begin.and_then(|at|text[at..].find("\\end{document}").map(|i|at+i)).unwrap_or(text.len());
    let preamble=&text[..begin.map(|i|i-"\\begin{document}".len()).unwrap_or(0)];
    for (index,raw) in preamble.lines().enumerate(){
        let clean=strip_comment(raw);let trimmed=clean.trim();
        if trimmed.contains("\\title")||trimmed.contains("\\author")||trimmed.contains("\\date"){
            push("metadata",raw,index+1,index+1,"preamble",&mut blocks);
        }
    }
    let body_start_line=text[..body_start].lines().count().max(1);
    for (index,raw) in text[body_start..body_end].lines().enumerate(){
        let line_no=body_start_line+index;let line=strip_comment(&mask_verb(raw));let trimmed=line.trim();
        if trimmed.starts_with("\\begin{thebibliography}"){
            if !paragraph.trim().is_empty(){push("paragraph",&paragraph,paragraph_start,line_no.saturating_sub(1),"",&mut blocks);paragraph.clear();}
            in_bib=true;paragraph_start=line_no+1;continue;
        }
        if trimmed.contains("\\end{thebibliography}"){
            flush_bib(&mut bib_entry,line_no.saturating_sub(1),&mut blocks,&mut references);
            in_bib=false;paragraph_start=line_no+1;continue;
        }
        if let Some(name)=env_name(trimmed,"\\begin{"){
            let math = MATH_ENVS.contains(&name.as_str());
            if env.is_none()&&math_at.is_none()&&!trimmed.starts_with("\\[")&&!trimmed.starts_with("$$")&&(name=="abstract"||math||TABLE_ENVS.contains(&name.as_str())||FIGURE_ENVS.contains(&name.as_str())){
                if !paragraph.trim().is_empty(){push("paragraph",&paragraph,paragraph_start,line_no.saturating_sub(1),"",&mut blocks);paragraph.clear();}
                flush_bib(&mut bib_entry,line_no.saturating_sub(1),&mut blocks,&mut references);
                env=Some((name.clone(),line_no,String::new()));
            }
        }
        if math_at.is_none()&&env.is_none(){
            if trimmed.starts_with("\\[")||trimmed.starts_with("$$"){
                if !paragraph.trim().is_empty(){push("paragraph",&paragraph,paragraph_start,line_no.saturating_sub(1),"",&mut blocks);paragraph.clear();}
                let marker=if trimmed.starts_with("\\["){"bracket"}else{"dollar"};
                math_at=Some((marker.to_owned(),line_no,String::new()));
            }
        }
        if let Some((name,start,body))=env.as_mut(){
            body.push_str(raw);body.push('\n');
            let end_marker = format!("\\end{{{name}}}");
            if trimmed.match_indices(end_marker.as_str()).any(|(at, _)| !crate::syntax::escaped(trimmed, at)){
                let env_name=name.clone();let start=*start;let body=std::mem::take(body);env=None;
                let k=if env_name=="abstract"{"abstract"}else if env_name=="array" && objects::diagram(&body).is_some(){"equation"}else{kind(&env_name,"")};
                push(k,&body,start,line_no,&env_name,&mut blocks);
                let record=json!({"kind":k,"environment":env_name,"line_start":start,"line_end":line_no,"raw":body.trim()});
                match k{
                    "equation"=>equations.push(record),
                    "table"=>tables.push(record),
                    "figure"=>{
                        if let Some(g)=command_arg(body.trim(),"\\includegraphics"){graphics.insert(g.to_owned());}
                        figures.push(record);
                    }
                    _=>{}
                }
                paragraph_start=line_no+1;continue;
            }
            continue;
        }
        if let Some((marker,start,body))=math_at.as_mut(){
            body.push_str(raw);body.push('\n');
            let close=marker.split('@').next().unwrap();
            let end_marker=if close=="dollar"{"$$"}else{"\\]"};
            let opening = if line_no == *start { 2 } else { 0 };
            let closes = trimmed.char_indices().any(|(at, _)| at >= opening
                && trimmed[at..].starts_with(end_marker) && !crate::syntax::escaped(trimmed, at));
            if closes{
                let marker=marker.clone();let start=*start;let body=std::mem::take(body);math_at=None;
                push("equation",&body,start,line_no,&marker,&mut blocks);
                equations.push(json!({"kind":"equation","environment":marker,"line_start":start,"line_end":line_no,"raw":body.trim()}));
                paragraph_start=line_no+1;continue;
            }
            continue;
        }
        if trimmed.starts_with("\\bibitem"){
            if !paragraph.trim().is_empty(){push("paragraph",&paragraph,paragraph_start,line_no.saturating_sub(1),"",&mut blocks);paragraph.clear();}
            flush_bib(&mut bib_entry,line_no.saturating_sub(1),&mut blocks,&mut references);
            let key=command_arg(trimmed,"\\bibitem").unwrap_or("").to_owned();
            bib_entry=Some((key,line_no,format!("{raw}\n")));
            paragraph_start=line_no+1;continue;
        }
        if let Some((_,_,ref mut body))=bib_entry.as_mut(){
            if trimmed.is_empty(){
                flush_bib(&mut bib_entry,line_no.saturating_sub(1),&mut blocks,&mut references);
            }else{
                body.push_str(raw);body.push('\n');
            }
            continue;
        }
        let _=in_bib;
        if trimmed.is_empty(){
            if !paragraph.trim().is_empty(){push("paragraph",&paragraph,paragraph_start,line_no.saturating_sub(1),"",&mut blocks);paragraph.clear();}
            paragraph_start=line_no+1;continue;
        }
        if trimmed.starts_with("\\section")||trimmed.starts_with("\\subsection")||trimmed.starts_with("\\subsubsection")||trimmed.starts_with("\\chapter"){
            if !paragraph.trim().is_empty(){push("paragraph",&paragraph,paragraph_start,line_no.saturating_sub(1),"",&mut blocks);paragraph.clear();}
            push("section",raw,line_no,line_no,"",&mut blocks);paragraph_start=line_no+1;continue;
        }
        if let Some(arg)=command_arg(&line,"\\label"){labels.insert(arg.to_owned());}
        if let Some(arg)=command_arg(&line,"\\includegraphics"){graphics.insert(arg.to_owned());}
        if paragraph.is_empty(){paragraph_start=line_no;}
        paragraph.push_str(raw);paragraph.push('\n');
    }
    flush_bib(&mut bib_entry,text.lines().count(),&mut blocks,&mut references);
    if !paragraph.trim().is_empty(){push("paragraph",&paragraph,paragraph_start,text.lines().count(),"",&mut blocks);}
    if let Some((marker, start, body)) = math_at {
        push("equation", &body, start, start + body.lines().count().saturating_sub(1), &marker, &mut blocks);
    } else if let Some((name, start, body)) = env.filter(|(name, _, _)| MATH_ENVS.contains(&name.as_str())) {
        push("equation", &body, start, start + body.lines().count().saturating_sub(1), &name, &mut blocks);
    }
    for rows in [&mut equations,&mut tables] {
        for (idx,record) in rows.iter_mut().enumerate() { objects::annotate(record,idx+1); }
    }
    for index in 2..blocks.len() {
        let (before, rest) = blocks.split_at_mut(index);
        let block = &mut rest[0];
        let equation = &before[index - 1];
        let prose = &before[index - 2];
        let adjacent = equation["locator"]["line_end"].as_u64()
            .zip(block["locator"]["line_start"].as_u64())
            .is_some_and(|(end, start)| start == end.saturating_add(1));
        if adjacent && block["kind"] == "paragraph" && equation["kind"] == "equation"
            && prose["kind"] == "paragraph" && block["text"].as_str().is_some_and(|text|
                text.split_whitespace().next().is_some_and(|word|
                    matches!(word.trim_end_matches(','), "where" | "with" | "and" | "or" | "which" | "that")))
        {
            block["continues_previous"] = json!(&prose["id"]);
        }
    }
    let uncommented=text.lines().map(strip_comment).collect::<Vec<_>>().join("\n");
    let custom_table_numbers=uncommented.contains(r"\thetable")||uncommented.contains(r"\setcounter{table}")||
        uncommented.contains(r"\numberwithin{table}")||uncommented.contains(r"\counterwithin{table}");
    let correspondence=objects::correspondence(&uncommented);
    let section_calls=objects::section_calls(&blocks)?;
    let citation_scan = bibliography_commands(&text);
    let display_math_controls = display_math_controls(&text);
    let figure_numbering = display_math_controls.is_array() && standard_figure_numbering(&uncommented, figures.len());
    static LABEL: OnceLock<Regex> = OnceLock::new();
    let mut label_counts = BTreeMap::new();
    for m in LABEL.get_or_init(|| Regex::new(r"\\label\s*\{([^{}]+)\}").unwrap()).captures_iter(&uncommented) {
        *label_counts.entry(m[1].to_owned()).or_insert(0usize) += 1;
    }
    Ok(json!({"schema_version":1,"structure_version":2,"format":"tex","part":name,"blocks":blocks,"section_calls":section_calls,"correspondence_notes":correspondence,
        "equations":equations,"tables":tables,"custom_table_numbers":custom_table_numbers,"figures":figures,"references":references,
        "citations":citation_scan.keys,"pending_citation_commands":citation_scan.pending,"labels":labels,"graphics":graphics,
        "math_aliases":math_aliases(&uncommented,&display_math_controls),"display_math_controls":display_math_controls,"figure_numbering":figure_numbering,"label_counts":label_counts,
        "source_fidelity":"not_assessed",
        "boundary":"TeX text is source-authored evidence for equations, tables and references. It does not prove the compiled PDF layout, figure graphics, page order or that the archive is the version of record."}))
}
fn adapt_ids(mut parsed:Value,id:&str)->Value{
    if let Some(calls)=parsed["section_calls"].as_array_mut(){
        for call in calls{
            for field in ["id","origin_block","target_block"]{
                if let Some(suffix)=call[field].as_str().and_then(|s|s.strip_prefix("__SOURCE__")){
                    call[field]=json!(format!("{id}{suffix}"));
                }
            }
        }
    }
    if let Some(rows)=parsed["blocks"].as_array_mut(){
        for row in rows{
            let n=row["id"].as_str().and_then(|s|s.rsplit("-tex-b").next()).unwrap_or("0");
            row["id"]=json!(format!("{id}-tex-b{n}"));
            if let Some(suffix) = row["continues_previous"].as_str().and_then(|s| s.strip_prefix("__SOURCE__")) {
                row["continues_previous"] = json!(format!("{id}{suffix}"));
            }
        }
    }
    parsed
}
#[derive(Default)]
struct BibliographyCommands {
    declarations: Vec<String>,
    keys: BTreeSet<String>,
    pending: Vec<String>,
    document_class: bool,
    input_positions: BTreeSet<(usize, usize)>,
    bibliography_positions: BTreeSet<(usize, usize)>,
    citation_positions: BTreeSet<(usize, usize)>,
}

pub(crate) fn visible_tex_line(raw: &str, html_comment: &mut bool) -> String {
    let line = mask_verb(raw);
    let mut visible = String::with_capacity(raw.len());
    let mut cursor = 0;
    while cursor < line.len() {
        if *html_comment {
            let end = raw[cursor..].find("-->").map(|relative| cursor + relative + "-->".len());
            let stop = end.unwrap_or(line.len());
            visible.extend(std::iter::repeat_n(' ', stop - cursor));
            cursor = stop;
            *html_comment = end.is_none();
            continue;
        }
        let next = line[cursor..].char_indices().find_map(|(offset, ch)| {
            let at = cursor + offset;
            ((ch == '%' && !crate::syntax::escaped(&line, at)) || (ch == '<' && line[at..].starts_with("<!--"))).then_some((at, ch))
        });
        let Some((at, marker)) = next else {
            visible.push_str(&line[cursor..]);
            break;
        };
        visible.push_str(&line[cursor..at]);
        if marker == '%' {
            visible.extend(std::iter::repeat_n(' ', line.len() - at));
            break;
        }
        cursor = at;
        *html_comment = true;
    }
    visible
}

fn bibliography_commands(source: &str) -> BibliographyCommands {
    scan_bibliography_commands(source, false)
}

pub(crate) fn visible_citation_positions(source: &str) -> Result<BTreeSet<(usize, usize)>> {
    let scan = bibliography_commands(source);
    ensure!(scan.pending.is_empty(), "Source scaffold contains an unresolved TeX citation context");
    Ok(scan.citation_positions)
}

fn scan_bibliography_commands(source: &str, include_bibliography_inputs: bool) -> BibliographyCommands {
    static COMMAND: OnceLock<Regex> = OnceLock::new();
    let command = COMMAND.get_or_init(|| Regex::new(r"\\([A-Za-z]+)\*?").unwrap());
    let mut parsed = BibliographyCommands::default();
    let mut html_comment = false;
    let mut visible = String::new();
    let mut starts = Vec::new();
    for raw in source.lines() {
        starts.push(visible.len());
        visible.push_str(&visible_tex_line(raw, &mut html_comment));
        visible.push('\n');
    }
    if html_comment { parsed.pending.push("unclosed_html_comment".to_owned()); }
    let mut literal_environment = None;
    let mut ignore_until = 0;
    let mut conditional_depth = 0;
    let mut deferred_macros = BTreeSet::new();
    for captures in command.captures_iter(&visible) {
        let entire = captures.get(0).unwrap();
        if entire.start() < ignore_until || crate::syntax::escaped(&visible, entire.start()) { continue; }
        let original = captures.get(1).unwrap().as_str();
        let name = original.to_ascii_lowercase();
        let tail = &visible[entire.end()..];
        let argument = objects::group(tail).map(|(arg, _)| arg.trim());
        if let Some(literal) = literal_environment {
            if original == "end" && argument == Some(literal) { literal_environment = None; }
            continue;
        }
        if conditional_depth > 0 {
            if original.starts_with("if") { conditional_depth += 1; }
            if original == "fi" { conditional_depth -= 1; }
            if conditional_depth == 1 && matches!(original, "else" | "or") {
                parsed.pending.push(original.to_owned());
            }
            continue;
        }
        if original.starts_with("if") {
            conditional_depth = 1;
            if original != "iffalse" { parsed.pending.push(original.to_owned()); }
            continue;
        }
        if original == "begin" && argument.is_some_and(|arg|
            matches!(arg, "comment" | "verbatim" | "verbatim*" | "Verbatim" | "lstlisting" | "minted")
                || (arg == "thebibliography" && !include_bibliography_inputs))
        {
            literal_environment = argument;
            continue;
        }
        if original == "end" && argument == Some("document") {
            break;
        }
        if original == "documentclass" { parsed.document_class = true; }
        if matches!(original, "newcommand" | "renewcommand" | "providecommand" | "DeclareRobustCommand") {
            let Some((target, mut rest)) = objects::group(tail) else {
                parsed.pending.push(original.to_owned());
                continue;
            };
            rest = rest.trim_start();
            while rest.starts_with('[') {
                let Some(end) = crate::syntax::balanced(rest, 0, '[', ']') else { break };
                rest = rest[end..].trim_start();
            }
            if let Some((body, after)) = objects::group(rest) {
                ignore_until = visible.len() - after.len();
                if command.captures_iter(body).any(|nested| {
                    let nested = nested.get(1).unwrap().as_str();
                    nested.to_ascii_lowercase().contains("cite") || deferred_macros.contains(nested)
                        || matches!(nested, "bibliography" | "addbibresource" | "input" | "include" | "subfile" | "import")
                }) {
                    deferred_macros.insert(target.trim().trim_start_matches('\\').to_owned());
                }
            }
            else { parsed.pending.push(original.to_owned()); }
            if ["cite", "bibliography", "bibresource", "\\input", "\\include"].iter().any(|token| target.contains(*token)) {
                parsed.pending.push(original.to_owned());
            }
            continue;
        }
        if matches!(original, "def" | "gdef" | "edef" | "xdef" | "input" | "include" | "subfile" | "import") {
            if matches!(original, "input" | "include") {
                let line = starts.partition_point(|start| *start <= entire.start()) - 1;
                parsed.input_positions.insert((line, entire.start() - starts[line]));
            }
            parsed.pending.push(original.to_owned());
            continue;
        }
        if deferred_macros.contains(original) {
            parsed.pending.push(original.to_owned());
            continue;
        }
        let bibliography = original == "bibliography";
        if bibliography {
            let line = starts.partition_point(|start| *start <= entire.start()) - 1;
            parsed.bibliography_positions.insert((line, entire.start() - starts[line]));
        }
        if name == "bibliography" && !bibliography {
            parsed.pending.push(original.to_owned());
            continue;
        }
        let citation = matches!(original, "cite" | "citep" | "citet" | "citealt" | "citealp" | "Citep" | "Citet" |
            "parencite" | "textcite" | "autocite" | "Parencite" | "Textcite" | "Autocite" |
            "nocite" | "citeauthor" | "citeyear" | "citeyearpar" | "Citeauthor");
        if !bibliography && !citation {
            if name == "addbibresource" || (name.contains("cite") && name != "citestyle") {
                parsed.pending.push(original.to_owned());
            }
            continue;
        }
        let mut argument = tail.trim_start();
        while argument.starts_with('[') {
            let Some(end) = crate::syntax::balanced(argument, 0, '[', ']') else { break };
            argument = argument[end..].trim_start();
        }
        let Some((argument, _)) = objects::group(argument) else {
            parsed.pending.push(original.to_owned());
            continue;
        };
        if citation {
            let line = starts.partition_point(|start| *start <= entire.start()) - 1;
            parsed.citation_positions.insert((line, entire.start() - starts[line]));
        }
        for value in argument.split(',').map(str::trim) {
            if bibliography {
                parsed.declarations.push(value.to_owned());
            } else if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_:-./+".contains(&byte)) {
                parsed.keys.insert(value.to_owned());
            } else {
                parsed.pending.push(original.to_owned());
            }
        }
    }
    if conditional_depth != 0 { parsed.pending.push("unclosed_conditional".to_owned()); }
    if literal_environment.is_some() { parsed.pending.push("unclosed_literal_environment".to_owned()); }
    parsed
}

fn cited_bibtex(main: &str, files: &BTreeMap<String, String>) -> Value {
    static ENTRY: OnceLock<Regex> = OnceLock::new();
    let entry = ENTRY.get_or_init(|| Regex::new(r"@([A-Za-z]+)").unwrap());
    let mut selected = BTreeSet::new();
    let commands = bibliography_commands(&files[main]);
    let mut pending_declarations = Vec::new();
    let candidates: Vec<_> = files.iter().filter(|(name, contents)|
        name.rsplit_once('.').is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("tex") || ext.eq_ignore_ascii_case("ltx"))
            && bibliography_commands(contents).document_class).map(|(name, _)| name.as_str()).collect();
    if candidates.as_slice() != &[main] {
        pending_declarations.push(json!({"reason":"unconfirmed_main_member","candidates":candidates}));
    }
    for name in &commands.declarations {
        if name.is_empty() || name.starts_with('/')
            || !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"/_- .".contains(&byte))
        {
            pending_declarations.push(json!({"name":name,"reason":"unsupported_bibliography_path"}));
            continue;
        }
        let file = if name.to_ascii_lowercase().ends_with(".bib") { name.to_owned() } else { format!("{name}.bib") };
        if join_relative(main, &file).is_none() {
            pending_declarations.push(json!({"name":name,"reason":"unsupported_bibliography_path"}));
            continue;
        }
        if let Some(path) = join_relative(main, &file).filter(|path| files.contains_key(path)) {
            selected.insert(path);
        } else {
            pending_declarations.push(json!({"name":name,"reason":"missing_bibliography_member"}));
        }
    }
    let keys = &commands.keys;
    let mut found = BTreeMap::<&str, Vec<Value>>::new();
    let mut unsupported_members = Vec::new();
    for path in &selected {
        let file = &files[path];
        let mut end = 0;
        for captures in entry.captures_iter(file) {
            let start = captures.get(0).unwrap().start();
            if start < end { continue; }
            let line_start = file[..start].rfind('\n').map_or(0, |at| at + 1);
            if file[line_start..start].trim_start().starts_with('%') { continue; }
            let after_type = captures.get(0).unwrap().end();
            let delimiter = file[after_type..].trim_start();
            let opening = file.len() - delimiter.len();
            // Brace records have a direct, unambiguous source range. Other
            // storage forms stay unresolved instead of guessing at a boundary.
            let Some(close) = delimiter.starts_with('{').then(||
                crate::syntax::balanced(file, opening, '{', '}')).flatten() else {
                unsupported_members.push(path);
                break;
            };
            end = close;
            let kind = captures.get(1).unwrap().as_str();
            if ["comment", "string", "preamble"].iter().any(|name| kind.eq_ignore_ascii_case(name)) { continue; }
            let Some((key, _)) = file[opening + 1..end - 1].split_once(',') else {
                unsupported_members.push(path);
                break;
            };
            let key = key.trim();
            if keys.contains(key) {
                found.entry(key).or_default().push(json!({"member":path,"decoded_byte_start":start,"decoded_byte_end":end,"raw":&file[start..end]}));
            }
        }
    }
    let mut entries = serde_json::Map::new();
    let mut pending = Vec::new();
    for key in keys {
        match found.remove(key.as_str()) {
            Some(mut matches) if matches.len() == 1 && unsupported_members.is_empty() && pending_declarations.is_empty() && commands.pending.is_empty() => {
                entries.insert(key.clone(), matches.pop().unwrap());
            }
            Some(matches) if matches.len() > 1 => pending.push(json!({"key":key,"reason":"ambiguous_entry"})),
            _ if !unsupported_members.is_empty() => pending.push(json!({"key":key,"reason":"unsupported_bibtex_member"})),
            _ if !pending_declarations.is_empty() || !commands.pending.is_empty() => pending.push(json!({"key":key,"reason":"bibliography_not_fully_resolved"})),
            _ => pending.push(json!({"key":key,"reason":"entry_not_resolved"})),
        }
    }
    json!({"members":selected,"unsupported_members":unsupported_members,"pending_declarations":pending_declarations,
        "pending_commands":commands.pending,"entries":entries,"pending":pending})
}

pub fn inspect(source:&Path,id:&str,expected:Option<&str>)->Result<Value>{
    ensure!(id.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)&&
        id.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'_'|b'-')),"Invalid source ID");
    let (p,raw,binding)=read_bound(source,expected)?;
    let files=source_files(p.file_name().and_then(|s|s.to_str()).context("TeX filename")?,&raw)?;
    ensure!(!files.is_empty(),"TeX source contains no readable text files");
    let main=main_file(&files)?;
    let mut seen=BTreeSet::new();
    let expanded=expand_inputs(&main,&files[&main],&files,&mut seen,0,true)?;
    let mut parsed=parse(&main,&expanded)?;
    parsed=adapt_ids(parsed,id);
    if files.keys().any(|name| name.to_ascii_lowercase().ends_with(".code.tex")
        || name.rsplit_once('.').is_some_and(|(_, ext)| TEX_STYLE_EXT.iter().any(|known| ext.eq_ignore_ascii_case(known))))
    {
        parsed["display_math_controls"] = Value::Null;
        parsed["math_aliases"] = Value::Null;
        parsed["figure_numbering"] = json!(false);
    }
    if seen.iter().any(|name| name.to_ascii_lowercase().ends_with(".bbl")) {
        let without_bbl = expand_inputs(&main, &files[&main], &files, &mut BTreeSet::new(), 0, false)?;
        let scan = bibliography_commands(&without_bbl);
        parsed["citations"] = json!(scan.keys);
        parsed["pending_citation_commands"] = json!(scan.pending);
    }
    if parsed["references"].as_array().is_some_and(Vec::is_empty) {
        parsed["bibtex_evidence"] = cited_bibtex(&main, &files);
    }
    parsed["source_file"]=binding;
    parsed["archive_files"]=json!(files.keys().collect::<Vec<_>>());
    parsed["main_file"]=json!(main);
    parsed["expanded_inputs"]=json!(seen.into_iter().collect::<Vec<_>>());
    Ok(parsed)
}
fn unfold_prose(text: &str) -> String {
    let mut output = String::new();
    let mut previous = "";
    static BLOCK_COMMAND: OnceLock<Regex> = OnceLock::new();
    let block_command = BLOCK_COMMAND.get_or_init(|| Regex::new(
        r"^\\(?:begin|end|item|par|section|subsection|subsubsection|chapter|paragraph|newpage|clearpage|noindent)\b"
    ).expect("static block command regex"));
    for line in text.lines() {
        if !output.is_empty() {
            if previous.trim().is_empty() || line.trim().is_empty()
                || previous.trim_end().ends_with("\\\\")
                || block_command.is_match(line.trim_start())
                || (block_command.is_match(previous.trim_start())
                    && !previous.trim_start().strip_prefix("\\item")
                        .is_some_and(|tail| tail.starts_with(char::is_whitespace) || tail.starts_with('[')))
                || line.trim_start().starts_with('%')
                || strip_comment(previous) != previous
            {
                output.push('\n');
            } else {
                output.truncate(output.trim_end_matches([' ', '\t']).len());
                output.push(' ');
            }
        }
        output.push_str(line.trim_start());
        previous = line;
    }
    output
}
#[cfg(test)]
#[test]
fn unfolds_item_text_without_merging_the_next_item() {
    let source = "\\item First item  \n  continues here.\n\\item Second item\\\\  \n  stays on another line.";
    assert_eq!(
        unfold_prose(source),
        "\\item First item continues here.\n\\item Second item\\\\  \nstays on another line."
    );
}

#[derive(Default)]
struct SourceMath<'a> {
    controls:BTreeSet<&'a str>,
    aliases:BTreeMap<&'a str,&'a str>,
}

impl<'a> SourceMath<'a> {
    fn new(structure:&'a Value)->Self {
        let controls:BTreeSet<_>=structure["display_math_controls"].as_array().into_iter().flatten().filter_map(Value::as_str)
            .filter(|s| DISPLAY_COMMANDS.contains(s) || DISPLAY_MATRICES.contains(s) || matches!(*s,SINGLE_ALIGNMENT|ARROW_ARRAY)).collect();
        let mut aliases=BTreeMap::new();
        if controls.contains("mathbb") {
            for (k,v) in structure["math_aliases"].as_object().into_iter().flatten() {
                let Some(v)=v.as_str() else {return Self{controls,aliases:BTreeMap::new()};};
                if k.len()!=1 || !k.as_bytes()[0].is_ascii_uppercase() || v.len()!=1 || !v.as_bytes()[0].is_ascii_uppercase() {
                    return Self{controls,aliases:BTreeMap::new()};
                }
                aliases.insert(k.as_str(),v);
            }
        }
        Self{controls,aliases}
    }

    fn expand(&self,raw:&str)->Option<String> {
        if self.aliases.is_empty() {return None;}
        static TOKEN:OnceLock<Regex>=OnceLock::new();
        let token=TOKEN.get_or_init(||Regex::new(r"\\[A-Za-z]+").unwrap());
        let mut out=String::new();
        let mut end=0;
        for hit in token.find_iter(raw) {
            if crate::syntax::escaped(raw,hit.start()) {continue;}
            if let Some(glyph)=self.aliases.get(&hit.as_str()[1..]) {
                out.push_str(&raw[end..hit.start()]);
                out.push_str(&format!(r"\mathbb{{{glyph}}}"));
                end=hit.end();
            }
        }
        if end==0 {return None;}
        out.push_str(&raw[end..]);
        Some(out)
    }

    fn inline(&self,body:&str)->Option<String> {
        let expanded=self.expand(body)?;
        display_body(&format!(r"\[{expanded}\]"),&self.controls)?;
        Some(expanded)
    }

    fn display<'b>(&self,raw:&'b str)->Option<std::borrow::Cow<'b,str>> {
        if let Some(expanded)=self.expand(raw) {
            return display_body(&expanded,&self.controls).map(|s|s.into_owned().into());
        }
        display_body(raw,&self.controls)
    }
}

fn render_prose_styles(mut text: &str, depth: usize, math:&SourceMath) -> String {
    if depth == 32 {
        return text.to_owned();
    }
    let mut output = String::with_capacity(text.len());
    let inactive = SourceMath::default();
    let math = if [r"\verb", r"\lstinline", r"\url", r"\href", "<!--", "\x60", "%"].iter().any(|marker| text.contains(*marker)) {
        &inactive
    } else {math};
    let mut group_depth=0isize;
    while !text.is_empty() {
        if let Some((open, close)) = [
            ("$$", "$$"), ("$", "$"), (r"\(", r"\)"), (r"\[", r"\]"),
        ].into_iter().find(|(open, _)| text.starts_with(open)) {
            let rest = &text[open.len()..];
            let Some((end, _)) = rest.match_indices(close)
                .find(|(i, _)| !crate::syntax::escaped(rest, *i)) else {
                output.push_str(text);
                break;
            };
            let expanded=(group_depth==0).then(||math.inline(&rest[..end])).flatten();
            let end = open.len() + end + close.len();
            if let Some(body)=expanded {output.push_str(open);output.push_str(&body);output.push_str(close);}
            else {output.push_str(&text[..end]);}
            text = &text[end..];
            continue;
        }
        let style = [(r"\emph", "*"), (r"\textit", "*"), (r"\textbf", "**")]
            .into_iter().find_map(|(command, marker)| {
                let (body, rest) = objects::group(text.strip_prefix(command)?)?;
                (!body.is_empty() && body.trim() == body).then_some((body, rest, marker))
            });
        if let Some((body, rest, marker)) = style {
            output.push_str(marker);
            output.push_str(&render_prose_styles(body, depth + 1, math));
            output.push_str(marker);
            text = rest;
        } else {
            let mut chars = text.chars();
            let first = chars.next().unwrap();
            output.push(first);
            if first=='{' {group_depth+=1;}
            if first=='}' {group_depth-=1;}
            if first == '\\' {
                // Keep escaped delimiters and the backslash of a control symbol together.
                if let Some(ch) = chars.next() {
                    output.push(ch);
                }
            }
            text = chars.as_str();
        }
    }
    output
}

fn strip_array_spacing_before_table(text: &str) -> &str {
    let trimmed = text.trim_end();
    let (prefix, line) = trimmed.rsplit_once('\n').unwrap_or(("", trimmed));
    let Some(args) = line.trim_start().strip_prefix(r"\renewcommand") else { return text };
    let Some((r"\arraystretch", number)) = objects::group(args) else { return text };
    let Some((number, rest)) = objects::group(number) else { return text };
    if rest.trim().is_empty() && number.trim().parse::<f64>().is_ok_and(|n| n.is_finite() && n > 0.0) {
        prefix.trim_end()
    } else {
        text
    }
}

#[test]
fn renders_emphasis_with_math_and_preserves_source_table_layout_evidence() {
    let raw = r"\begin{document}
and the \emph{$(u,v)$-persistent Mayer path Betti number} is $\textbf{x}$.
\begin{center}
\renewcommand{\arraystretch}{1.2}
\begin{tabular}{lc}
step & 8 \\
\end{tabular}
\end{center}
\end{document}";
    let parsed = parse("source.tex", raw).unwrap();
    let visible = render_clean_markdown(&parsed);
    assert!(visible.contains(r"*$(u,v)$-persistent Mayer path Betti number* is $\textbf{x}$"));
    assert!(!visible.contains("arraystretch"));
    assert!(visible.contains("step & 8"));
    assert!(parsed["blocks"].to_string().contains("arraystretch"));
}

fn render_clean_markdown(parsed:&Value)->String{
    render_source_markdown(parsed, &Value::Null, &BTreeMap::new(), &SourceMath::default())
}

fn render_source_markdown(parsed:&Value, tables:&Value, equations:&BTreeMap<&str, std::borrow::Cow<'_, str>>,math:&SourceMath)->String{
    let tables: BTreeMap<_,_> = tables["fragments"].as_array().into_iter().flatten()
        .filter_map(|fragment| Some((fragment["line_start"].as_u64()?, fragment["markdown"].as_str()?))).collect();
    let mut out=String::from("<!-- Derived from TeX source for reading/translation aid. Verify visible page order, headers & figures against PDF renders. -->\n\n");
    let mut refs_header=false;
    let mut blocks = parsed["blocks"].as_array().into_iter().flatten().peekable();
    while let Some(b) = blocks.next() {
        let id=b["id"].as_str().unwrap_or("");
        let kind=b["kind"].as_str().unwrap_or("paragraph");
        let text=b["text"].as_str().unwrap_or("").trim();
        if text.is_empty(){continue;}
        match kind{
            "metadata"=>{
                if let Some(t)=command_arg(text,"\\title"){
                    out.push_str(&format!("# {t}\n\n"));
                }else{
                    out.push_str(&format!("<!-- {id} -->\n{text}\n\n"));
                }
            }
            "abstract"=>{
                let prose = text.strip_prefix("\\begin{abstract}")
                    .and_then(|raw| raw.strip_suffix("\\end{abstract}")).unwrap_or(text);
                out.push_str(&format!("## Abstract <!-- {id} -->\n\n{}\n\n", render_prose_styles(&unfold_prose(prose.trim()), 0,math)));
            }
            "section"=>{
                let prefix=if text.starts_with("\\subsubsection"){"####"}
                    else if text.starts_with("\\subsection"){"###"}
                    else{"##"};
                let heading=command_arg(text,"\\subsubsection*")
                    .or_else(||command_arg(text,"\\subsubsection"))
                    .or_else(||command_arg(text,"\\subsection*"))
                    .or_else(||command_arg(text,"\\subsection"))
                    .or_else(||command_arg(text,"\\section*"))
                    .or_else(||command_arg(text,"\\section"))
                    .or_else(||command_arg(text,"\\chapter*"))
                    .or_else(||command_arg(text,"\\chapter"))
                    .unwrap_or(text);
                out.push_str(&format!("{prefix} {heading} <!-- {id} -->\n\n"));
            }
            "equation"|"table"|"figure"=>{
                if let Some(body) = (kind == "equation").then(|| equations.get(id)).flatten() {
                    out.push_str(&format!("<!-- {id} ({kind}) -->\n$$\n{body}\n$$\n\n"));
                    continue;
                }
                if let Some(markdown) = (kind == "table").then(|| {
                    tables.get(&b["locator"]["line_start"].as_u64()?).copied()
                }).flatten() {
                    out.push_str(&format!("<!-- {id} ({kind}) -->\n{markdown}\n"));
                    continue;
                }
                out.push_str(&format!("<!-- {id} ({kind}) -->\n{text}\n\n"));
            }
            "reference"=>{
                if !refs_header{out.push_str("## References\n\n");refs_header=true;}
                let single=text.lines().map(str::trim).filter(|s|!s.is_empty()).collect::<Vec<_>>().join(" ");
                out.push_str(&format!("- <!-- {id} --> {single}\n"));
            }
            _=>{
                let text = if kind == "paragraph" && blocks.peek().is_some_and(|next| {
                    next["kind"] == "table" && next["locator"]["line_start"].as_u64().zip(b["locator"]["line_end"].as_u64())
                        .is_some_and(|(start, end)| start == end + 1)
                }) {
                    strip_array_spacing_before_table(text)
                } else {
                    text
                };
                if text.is_empty() {
                    out.push_str(&format!("<!-- {id} -->\n\n"));
                    continue;
                }
                let joined = render_prose_styles(&unfold_prose(text), 0,math);
                out.push_str(&format!("<!-- {id} --> {joined}\n\n"));
            }
        }
    }
    out
}
pub fn detect_arxiv_id(value:&Value,extra_text:Option<&str>)->Option<String>{
    static PREFIXED:OnceLock<Regex>=OnceLock::new();
    static BARE:OnceLock<Regex>=OnceLock::new();
    let prefixed=PREFIXED.get_or_init(||Regex::new(r"(?i)(?:arxiv\s*[:./]\s*|arxiv\.org/(?:abs|pdf|e-print)/)([0-9]{4}\.[0-9]{4,5}(?:v[0-9]+)?|[a-z-]+(?:\.[A-Z]{2})?/[0-9]{7}(?:v[0-9]+)?)").unwrap());
    let bare=BARE.get_or_init(||Regex::new(r"^([0-9]{4}\.[0-9]{4,5}(?:v[0-9]+)?|[a-z-]+(?:\.[A-Z]{2})?/[0-9]{7}(?:v[0-9]+)?)$").unwrap());
    let check_str=|s:&str,allow_bare:bool|->Option<String>{
        if let Some(c)=prefixed.captures(s){
            let id=c.get(1)?.as_str().trim_end_matches(".pdf");
            if id.len()<=40{return Some(id.to_owned());}
        }
        if allow_bare{
            let t=s.trim().trim_end_matches(".pdf");
            if t.len()<=40 && bare.is_match(t){return Some(t.to_owned());}
        }
        None
    };
    if let Some(s)=value.as_str(){
        if let Some(id)=check_str(s,true){return Some(id);}
    }
    let data=if value.get("raw").and_then(|r|r.get("data")).is_some(){&value["raw"]["data"]}
        else if value.get("data").is_some(){&value["data"]}
        else{value};
    for key in ["DOI","doi","url","archiveID","extra","libraryCatalog"]{
        if let Some(s)=data.get(key).and_then(Value::as_str){
            if let Some(id)=check_str(s,key=="archiveID"){return Some(id);}
        }
    }
    if let Some(t)=extra_text{
        if let Some(id)=check_str(t,false){return Some(id);}
    }
    fn walk(v:&Value,f:&dyn Fn(&str,bool)->Option<String>)->Option<String>{
        match v{
            Value::String(s)=>f(s,false),
            Value::Array(a)=>a.iter().find_map(|x|walk(x,f)),
            Value::Object(m)=>m.values().find_map(|x|walk(x,f)),
            _=>None,
        }
    }
    walk(value,&check_str)
}
pub fn summarize_prepared(parsed:&Value,arxiv_id:Option<&str>)->Value{
    json!({
        "schema_version":1,
        "status":"ok",
        "format":"tex",
        "arxiv_id":arxiv_id,
        "main_file":parsed["main_file"],
        "source_file":parsed["source_file"],
        "clean_markdown":parsed.get("clean_markdown").cloned().unwrap_or(Value::Null),
        "structure_json":parsed.get("structure_json").cloned().unwrap_or(Value::Null),
        "native_text":parsed.get("native_text").cloned().unwrap_or(Value::Null),
        "native_document":parsed.get("native_document").cloned().unwrap_or(Value::Null),
        "counts":{
            "blocks":parsed["blocks"].as_array().map_or(0,Vec::len),
            "equations":parsed["equations"].as_array().map_or(0,Vec::len),
            "tables":parsed["tables"].as_array().map_or(0,Vec::len),
            "figures":parsed["figures"].as_array().map_or(0,Vec::len),
            "references":parsed["references"].as_array().map_or(0,Vec::len),
            "citations":parsed["citations"].as_array().map_or(0,Vec::len),
            "graphics":parsed["graphics"].as_array().map_or(0,Vec::len),
        },
        "source_fidelity":parsed["source_fidelity"],
        "boundary":parsed["boundary"],
    })
}
pub fn fetch_and_prepare(target:&Value,destination:&Path,source_id:&str,pdf_path:Option<&Path>,timeout_seconds:u64,compact:bool)->Result<Value>{
    ensure!(source_id.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)&&
        source_id.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'_'|b'-')),"Invalid source ID");
    ensure!(!destination.is_symlink(),"Refusing a symlink TeX evidence directory");
    let mut arxiv_id=detect_arxiv_id(target,None);
    if arxiv_id.is_none(){
        if let Some(pdf)=pdf_path{
            if let Ok(mut b)=crate::pdfcraft_backend::Backend::open(pdf,None){
                if let Ok(t)=b.text(1){
                    arxiv_id=detect_arxiv_id(&Value::Null,t["plain_text"].as_str());
                }
            }
        }
    }
    let Some(arxiv_id)=arxiv_id else{
        return Ok(json!({"schema_version":1,"status":"not_arxiv","fallback":"pdf_layout"}));
    };
    static SAFE_ID:OnceLock<Regex>=OnceLock::new();
    let safe_rx=SAFE_ID.get_or_init(||Regex::new(r"^(?:[0-9]{4}\.[0-9]{4,5}(?:v[0-9]+)?|[a-z-]+(?:\.[A-Z]{2})?/[0-9]{7}(?:v[0-9]+)?)$").unwrap());
    ensure!(arxiv_id.len()<=40&&safe_rx.is_match(&arxiv_id),"Invalid or unsafe arXiv ID: {arxiv_id}");
    fs::create_dir_all(destination)?;
    let dir=files::canonical(destination)?;
    let structure_path=dir.join("tex-structure.json");
    let clean_path=dir.join("clean-source.md");
    if structure_path.is_file()&&clean_path.is_file(){
        let mut loaded=crate::pipeline::read_json(&structure_path)?;
        loaded["structure_json"]=check_ledger::bind_file(&structure_path)?;
        loaded["clean_markdown"]=check_ledger::bind_file(&clean_path)?;
        return Ok(if compact{summarize_prepared(&loaded,Some(&arxiv_id))}else{loaded});
    }
    let safe_file=arxiv_id.replace('/',"_");
    let archive_path=dir.join(format!("arxiv-{safe_file}.eprint"));
    if !archive_path.is_file(){
        let url=format!("https://arxiv.org/e-print/{arxiv_id}");
        let tmp=tempfile::Builder::new().prefix(".pending-arxiv-").tempfile_in(&dir)?;
        let tmp_path=tmp.path().to_path_buf();
        drop(tmp);
        let timeout=timeout_seconds.clamp(5,300).to_string();
        let curl=if cfg!(windows){"curl.exe"}else{"curl"};
        let output=Command::new(curl)
            .args(["--silent","--show-error","--fail","--location","--max-redirs","5","--max-time",&timeout,
                "--max-filesize","67108864","-A","z2o-rust/2.0","-o"])
            .arg(&tmp_path).arg(&url).output();
        let ok=match output{
            Ok(out) if out.status.success()=>true,
            Ok(out)=>{
                let _=fs::remove_file(&tmp_path);
                let msg=String::from_utf8_lossy(&out.stderr).trim().to_owned();
                return Ok(json!({"schema_version":1,"status":"unavailable","arxiv_id":arxiv_id,"reason":msg,"fallback":"pdf_layout"}));
            }
            Err(e)=>{
                let _=fs::remove_file(&tmp_path);
                return Ok(json!({"schema_version":1,"status":"unavailable","arxiv_id":arxiv_id,"reason":format!("{e:#}"),"fallback":"pdf_layout"}));
            }
        };
        if ok{
            let head=fs::read(&tmp_path).unwrap_or_default();
            let prefix=String::from_utf8_lossy(&head[..head.len().min(64)]).trim_start().to_ascii_lowercase();
            if head.starts_with(b"%PDF-")||prefix.starts_with("<!doctype")||prefix.starts_with("<html")||head.is_empty(){
                let _=fs::remove_file(&tmp_path);
                return Ok(json!({"schema_version":1,"status":"unavailable","arxiv_id":arxiv_id,
                    "reason":"arXiv returned PDF, HTML or empty payload instead of TeX source","fallback":"pdf_layout"}));
            }
            if let Err(e)=fs::rename(&tmp_path,&archive_path){
                let _=fs::remove_file(&tmp_path);
                return Err(e.into());
            }
        }
    }
    match prepare(&archive_path,source_id,&dir,None){
        Ok(parsed)=>Ok(if compact{summarize_prepared(&parsed,Some(&arxiv_id))}else{parsed}),
        Err(e)=>Ok(json!({"schema_version":1,"status":"unavailable","arxiv_id":arxiv_id,
            "archive":check_ledger::bind_file(&archive_path).ok(),
            "reason":format!("{e:#}"),"fallback":"pdf_layout"})),
    }
}
pub fn prepare(source:&Path,id:&str,directory:&Path,expected:Option<&str>)->Result<Value>{
    let mut parsed=inspect(source,id,expected)?;
    let source_binding=parsed["source_file"].clone();
    ensure!(!directory.is_symlink(),"Refusing a symlink TeX evidence directory");
    fs::create_dir_all(directory)?;
    let directory=files::canonical(directory)?;
    let raw=fs::read(path_text_source(&source_binding)?)?;
    let files=source_files(path_text_source(&source_binding)?.file_name().and_then(|s|s.to_str()).context("TeX filename")?,&raw)?;
    let mut text=String::new();
    for row in parsed["blocks"].as_array().context("TeX blocks")?{
        text+=&format!("[{} | {} | L{}-{}]\n{}\n\n",row["id"].as_str().unwrap(),row["kind"].as_str().unwrap(),
            row["locator"]["line_start"],row["locator"]["line_end"],row["text"].as_str().unwrap());
    }
    let clean=render_clean_markdown(&parsed);
    let mut source_tex=Vec::new();
    for(name,body)in &files{source_tex.extend_from_slice(format!("%% ==== {name} ====\n{body}\n\n").as_bytes());}
    parsed["native_document"]=write_new(&directory,"source.tex",&source_tex)?;
    parsed["native_text"]=write_new(&directory,"native-blocks.txt",text.as_bytes())?;
    parsed["clean_markdown"]=write_new(&directory,"clean-source.md",clean.as_bytes())?;
    let mut json_bytes=serde_json::to_vec_pretty(&parsed)?;json_bytes.push(b'\n');
    parsed["structure_json"]=write_new(&directory,"tex-structure.json",&json_bytes)?;
    Ok(parsed)
}
/// Read a hash-bound structure receipt. Old receipts are upgraded in memory
/// from the original archive after verifying its recorded hash.
pub(crate) fn bound_structure(binding:&Value,base:&Path)->Result<Value>{
    let path=base.join(crate::path(&binding["path"])?);
    let bytes=fs::read(path)?;
    ensure!(binding["sha256"]==files::digest(&bytes),"TeX structure hash mismatch");
    let parsed:Value=serde_json::from_slice(&bytes)?;
    ensure!(parsed["schema_version"]==1 && parsed["format"]=="tex" && parsed["blocks"].as_array().is_some_and(|v|!v.is_empty())
        && parsed["source_file"]["sha256"].as_str().is_some_and(|h|h.len()==64 && h.bytes().all(|b|b.is_ascii_hexdigit())),"Expected source-bound TeX structure receipt");
    if parsed["structure_version"]==2 {
        ensure!(["tables","equations","correspondence_notes","section_calls"].iter().all(|k|parsed[*k].is_array()),"Incomplete TeX structure receipt");
        ensure!(parsed["section_calls"]==json!(objects::section_calls(parsed["blocks"].as_array().context("TeX blocks")?)?),
            "Incomplete or changed TeX section occurrence inventory");
        return Ok(parsed);
    }
    ensure!(parsed["structure_version"].is_null()||parsed["structure_version"]==1,"Unsupported TeX structure version");
    let source=&parsed["source_file"];
    let id=parsed["blocks"][0]["id"].as_str().and_then(|s|s.rsplit_once("-tex-b")).map(|(id,_)|id).unwrap_or("main");
    inspect(&crate::path(&source["path"] )?,id,Some(source["sha256"].as_str().context("TeX source hash")?))
}
/// Generate a source-bound scaffold for review. Complex TeX commands are
/// deliberately retained as evidence for the downstream source review.
pub fn draft_from_tex(binding: &Value, properties: &Value, item_type: &str, output: &Path) -> Result<Value> {
    crate::pipeline::ensure_outside_vault(output)?;
    let structure = bound_structure(binding, Path::new("."))?;
    let markdown = render_clean_markdown(&structure);
    let draft = crate::properties::build(markdown.as_bytes(), item_type, properties)?;
    crate::pipeline::publish(output, &draft)?;
    Ok(json!({
        "status":"source_scaffold", "candidate":check_ledger::bind_file(output)?,
        "source_structure":binding, "block_count":structure["blocks"].as_array().map_or(0, Vec::len),
        "reference_count":structure["references"].as_array().map_or(0, Vec::len),
        "source_fidelity":"not_assessed"
    }))
}

pub(crate) fn source_table_fragments(structure: &Value) -> Value {
    let mut fragments = Vec::new();
    let mut pending = Vec::new();
    let mut delivery = serde_json::Map::new();
    let mut numbered = 0;
    let math=SourceMath::new(structure);
    for table in structure["tables"].as_array().into_iter().flatten() {
        let result = if matches!(table["numbering"].as_str(), Some("automatic" | "explicit")) {
            numbered += 1;
            if let Some(number) = table["original_number"].as_str() {
                objects::render_source_table(table, Some(number),&math)
            } else if structure["custom_table_numbers"] == true {
                Err(anyhow::anyhow!("Verify custom table numbering against the source"))
            } else {
                objects::render_source_table(table, Some(&numbered.to_string()),&math)
            }
        } else {
            objects::render_source_table(table, None,&math)
        };
        match result {
            Ok(fragment) => {
                let anchor = fragment["anchor"].as_str().expect("renderer supplies the table anchor");
                delivery.insert(anchor.to_owned(), json!({"source_tables":[fragment["source_table"]]}));
                fragments.push(fragment);
            }
            Err(error) => pending.push(json!({"kind":"table","source_table":table["navigation_index"],
                "line_start":table["line_start"],"line_end":table["line_end"],"reason":error.to_string()})),
        }
    }
    json!({"fragments":fragments,"table_delivery":delivery,"pending":pending})
}

const DISPLAY_COMMANDS: &[&str] = &[
    "alpha", "beta", "gamma", "delta", "epsilon", "varepsilon", "eta", "theta", "kappa", "lambda", "xi", "pi", "rho",
    "sigma", "tau", "phi", "varphi", "psi", "omega", "Gamma", "Delta", "Theta", "Lambda", "Pi", "Sigma", "Phi", "Psi", "Omega",
    "partial", "nabla", "infty", "frac", "dfrac", "tfrac", "sqrt", "sum", "prod", "int", "lim", "min", "max", "dim", "ker",
    "text", "textit", "textbf", "operatorname", "rm", "mathrm", "mathbf", "mathbb", "mathcal", "mathsf", "mathtt", "vec", "overline", "underline", "hat", "widehat", "bar",
    "le", "leq", "ge", "geq", "ne", "neq", "in", "notin", "subset", "subseteq", "supseteq", "cup", "cap", "bigcap", "bigcup", "sqcup",
    "times", "cdot", "circ", "oplus", "pm", "mp", "cong", "simeq", "sim", "approx", "equiv", "perp", "mid", "sharp",
    "to", "rightarrow", "leftarrow", "leftrightarrow", "longleftrightarrow", "longrightarrow", "xrightarrow", "mapsto", "downarrow",
    "langle", "rangle", "lvert", "rvert", "left", "right", "big", "bigl", "bigr", "Big", "Bigl", "Bigr", "bigg", "biggl", "biggr",
    "cdots", "ldots", "dots", "vdots", "ddots", "quad", "qquad", "colon", "sin", "cos", "tan", "log", "ln", "exp",
];
const DISPLAY_MATRICES: &[&str] = &["matrix", "pmatrix", "bmatrix", "Bmatrix", "vmatrix", "Vmatrix", "smallmatrix"];
const ARROW_ARRAY:&str="arrow_array";
const SINGLE_ALIGNMENT: &str = "single_pair_alignment";

fn display_math_controls(source: &str) -> Value {
    static COMMAND: OnceLock<Regex> = OnceLock::new();
    static DEFINITION: OnceLock<Regex> = OnceLock::new();
    let command = COMMAND.get_or_init(|| Regex::new(r"\\([A-Za-z]+)|\^\^").unwrap());
    let definition = DEFINITION.get_or_init(|| Regex::new(r"^\*?\s*\{\s*\\([A-Za-z]+)\s*\}").unwrap());
    let mut visible = String::new();
    for raw in source.lines() {
        visible.push_str(&strip_comment(&mask_verb(raw)));
        visible.push('\n');
    }
    let mut literal = None;
    let mut conditional_depth = 0;
    let mut brace_depth = 0isize;
    let mut cursor = 0;
    let mut in_document = false;
    let mut overridden = BTreeSet::new();
    for hit in command.captures_iter(&visible) {
        let entire = hit.get(0).unwrap();
        let start = entire.start();
        if literal.is_none() && conditional_depth == 0 {
            for (offset, symbol) in visible[cursor..start].char_indices() {
                if matches!(symbol, '{' | '}') && !crate::syntax::escaped(&visible, cursor + offset) {
                    brace_depth += if symbol == '{' { 1 } else { -1 };
                }
            }
        }
        cursor = entire.end();
        let Some(name) = hit.get(1).map(|name| name.as_str()) else {
            if literal.is_none() { return Value::Null; }
            continue;
        };
        if crate::syntax::escaped(&visible, start) { continue; }
        let rest = &visible[cursor..];
        let argument = objects::group(rest).map(|(arg, _)| arg.trim());
        if let Some(environment) = literal {
            if name == "end" && argument == Some(environment) { literal = None; }
            continue;
        }
        if name == "begin" && argument.is_some_and(|arg| matches!(arg,
            "comment" | "verbatim" | "verbatim*" | "Verbatim" | "lstlisting" | "minted"))
        {
            if brace_depth != 0 { return Value::Null; }
            literal = argument;
            continue;
        }
        if conditional_depth > 0 {
            if name.starts_with("if") { conditional_depth += 1; }
            if name == "fi" { conditional_depth -= 1; }
            if conditional_depth == 1 && matches!(name, "else" | "or") { return Value::Null; }
            continue;
        }
        if name == "iffalse" { conditional_depth = 1; continue; }
        if name.starts_with("if") || name.ends_with("CommandCopy") || name.starts_with("DeclareMath") { return Value::Null; }
        if brace_depth == 0 && argument == Some("document") {
            if name == "begin" { in_document = true; }
            if name == "end" && in_document { break; }
        }
        match name {
            "newcommand" | "renewcommand" | "providecommand" => {
                let Some(target) = definition.captures(rest).and_then(|hit| hit.get(1)) else { return Value::Null; };
                if matches!(target.as_str(), "begin" | "end" | "displaymath" | "enddisplaymath" | "equation" | "endequation" | "math" | "endmath") {
                    return Value::Null;
                }
                overridden.insert(target.as_str());
            }
            "def" | "gdef" | "edef" | "xdef" | "let" | "futurelet" | "catcode" | "csname" | "input" | "include" |
            "RequirePackage" | "DeclareRobustCommand" | "DeclareTextFontCommand" | "DeclareOldFontCommand" | "DeclareFontShape" |
            "DeclareMathOperator" | "DeclareMathSymbol" | "DeclareMathDelimiter" |
            "DeclareMathAlphabet" | "DeclareSymbolFont" | "SetMathAlphabet" | "newenvironment" | "renewenvironment" |
            "mathcode" | "Umathcode" | "delcode" | "lccode" | "uccode" | "endlinechar" | "escapechar" | "expandafter" |
            "scantokens" | "ExplSyntaxOn" | "makeatletter" | "directlua" | "InputIfFileExists" |
            "NewDocumentCommand" | "RenewDocumentCommand" | "ProvideDocumentCommand" | "DeclareDocumentCommand" |
            "NewDocumentEnvironment" | "RenewDocumentEnvironment" | "ProvideDocumentEnvironment" | "DeclareDocumentEnvironment" |
            "chardef" | "mathchardef" | "Umathchardef" | "everymath" | "everydisplay" | "afterassignment" | "aftergroup" |
            "AddToHook" | "AddToHookNext" => return Value::Null,
            "documentclass" => {
                if !matches!(command_arg(&visible[start..], "\\documentclass"), Some("article" | "book" | "report")) { return Value::Null; }
            }
            "usepackage" => {
                let Some(packages) = command_arg(&visible[start..], "\\usepackage") else { return Value::Null; };
                if packages.split(',').map(str::trim).any(|name| !matches!(name,
                    "amsmath" | "amssymb" | "amsfonts" | "amsthm" | "blindtext" | "geometry" | "graphicx" | "tikz" | "tikz-cd" |
                    "float" | "booktabs" | "wrapfig" | "authblk" | "hyperref" | "orcidlink" | "multirow" | "listings" |
                    "subcaption" | "babel" | "titlesec" | "xy")) { return Value::Null; }
            }
            _ => {}
        }
    }
    if literal.is_some() || conditional_depth != 0 { return Value::Null; }
    let matrix_redefined = overridden.iter().any(|name| {
        let environment = name.strip_prefix("end").unwrap_or(name);
        environment == "array" || DISPLAY_MATRICES.contains(&environment)
            || matches!(*name, "left" | "right" | "lvert" | "rvert" | "lVert" | "rVert" | "lbrace" | "rbrace")
    });
    let matrices = DISPLAY_MATRICES.iter().filter(|_| !matrix_redefined);
    let align = !matrix_redefined && !["align", "endalign", "aligned", "endaligned", "tag", "notag", "nonumber"]
        .iter().any(|name| overridden.contains(name));
    let italic_changed = ["itshape", "itdefault", "fontshape", "selectfont"].iter().any(|name| overridden.contains(name));
    let bold_changed = ["bfseries", "bfdefault", "fontseries", "selectfont"].iter().any(|name| overridden.contains(name));
    let arrow_array=!matrix_redefined && visible.split_once(r"\begin{document}").is_some_and(|(preamble,_)|
        preamble_package(preamble,&["amsmath"]) && preamble.lines().map(str::trim).filter(|s|!s.is_empty()).all(standard_preamble_line));
    json!(DISPLAY_COMMANDS.iter().chain(matrices).copied().filter(|name| !overridden.contains(name) && !(*name == "textit" && italic_changed) && !(*name == "textbf" && bold_changed))
        .chain(align.then_some(SINGLE_ALIGNMENT)).chain(arrow_array.then_some(ARROW_ARRAY)).collect::<Vec<_>>())
}

fn display_body<'a>(raw: &'a str, controls: &BTreeSet<&str>) -> Option<std::borrow::Cow<'a, str>> {
    let raw = raw.trim();
    let alignment = raw.starts_with("\\begin{align*}");
    if alignment && !controls.contains(SINGLE_ALIGNMENT) { return None; }
    let body = [("\\[", "\\]"), ("$$", "$$"),
        ("\\begin{displaymath}", "\\end{displaymath}"), ("\\begin{equation*}", "\\end{equation*}"),
        ("\\begin{align*}", "\\end{align*}")]
        .into_iter().find_map(|(opening, closing)| {
            let body = raw.strip_prefix(opening)?.strip_suffix(closing)?;
            (!crate::syntax::escaped(raw, raw.len() - closing.len())).then_some(body)
        })?;
    if !alignment && body.trim_start().starts_with(r"\begin{array}") && controls.contains(ARROW_ARRAY) {
        let array=body.trim();
        if objects::diagram(array)!=Some(array) {return None;}
        let (columns, tail)=objects::group(array.strip_prefix(r"\begin{array}")?)?;
        if !(2..=32).contains(&columns.len()) || !columns.bytes().all(|c|matches!(c,b'l'|b'c'|b'r')) {return None;}
        let cells=tail.strip_suffix(r"\end{array}")?.trim();
        let cells=cells.strip_suffix(r"\\").unwrap_or(cells);
        if cells.contains(r"\begin") || cells.contains(r"\end") || cells.contains(r"\&") {return None;}
        let rows:Vec<_>=cells.split(r"\\").collect();
        if !(2..=64).contains(&rows.len()) || !cells.contains(r"\downarrow")
            || !(cells.contains(r"\xrightarrow") || cells.contains(r"\rightarrow")) {return None;}
        for row in rows {
            let values:Vec<_>=row.split('&').collect();
            if !(2..=columns.len()).contains(&values.len()) || values.iter().all(|s|s.trim().is_empty()) {return None;}
            for cell in values.into_iter().map(str::trim).filter(|s| !s.is_empty()) {
                if cell.contains(['#','~','@']) || cell.starts_with(['[','*']) {return None;}
                display_body(&format!("\\[{cell}\\]"),controls)?;
            }
        }
        return Some(body.lines().filter(|s| !s.trim().is_empty()).collect::<Vec<_>>().join("\n").into());
    }
    let body = if alignment { body } else { body.trim() };
    if body.trim().is_empty() || (alignment && body.trim_start().starts_with('['))
        || body.contains("<!--") || body.contains("-->") || body.contains("^^") {
        return None;
    }
    static CONTROL: OnceLock<Regex> = OnceLock::new();
    let control = CONTROL.get_or_init(|| Regex::new(r"^\\([A-Za-z]+|[,;:! {}|\\])").unwrap());
    let mut depth = 0usize;
    let mut matrices = Vec::new();
    let mut alignment_column = false;
    let mut rest = body;
    while let Some(symbol) = rest.chars().next() {
        if symbol == '\\' {
            let token = control.captures(rest)?;
            if controls.is_empty() { return None; }
            rest = &rest[token.get(0)?.end()..];
            let in_matrix = matrices.last().is_some_and(|&(_, at)| at == depth);
            match &token[1] {
                "begin" | "end" => {
                    let (env, tail) = objects::group(rest)?;
                    if !DISPLAY_MATRICES.contains(&env) || !controls.contains(env) { return None; }
                    if &token[1] == "begin" {
                        matrices.push((env, depth));
                    } else if matrices.pop() != Some((env, depth)) {
                        return None;
                    }
                    rest = tail;
                }
                "\\" if in_matrix && !rest.trim_start().starts_with(['[', '*']) => {}
                "\\" if alignment && matrices.is_empty() && depth == 0 && alignment_column
                    && !rest.trim_start().starts_with(['[', '*']) => alignment_column = false,
                "," | ";" | ":" | "!" | " " | "{" | "}" | "|" => {}
                name @ ("textit"|"textbf") => {
                    let (text, tail) = objects::group(rest)?;
                    if !controls.contains(name) || text.trim().is_empty()
                        || !text.bytes().all(|c| c.is_ascii_alphabetic() || c == b' ') { return None; }
                    rest = tail;
                }
                name if DISPLAY_COMMANDS.contains(&name) && controls.contains(name) => {}
                _ => return None,
            }
            continue;
        }
        match symbol {
            '{' => depth += 1,
            '}' => {
                depth = depth.checked_sub(1)?;
                if matrices.last().is_some_and(|&(_, at)| depth < at) { return None; }
            }
            '$' | '%' => return None,
            '&' if matrices.last().is_some_and(|&(_, at)| at == depth) => {}
            '&' if alignment && matrices.is_empty() && depth == 0 && !alignment_column => alignment_column = true,
            '&' => return None,
            _ => {}
        }
        rest = &rest[symbol.len_utf8()..];
    }
    if depth != 0 || !matrices.is_empty() || (alignment && !alignment_column) { return None; }
    if alignment {
        Some(format!("\\begin{{aligned}}{body}\\end{{aligned}}").into())
    } else {
        Some(body.into())
    }
}

pub(crate) fn source_assembly_scaffold(structure: &Value, tables: &Value) -> (String, Value) {
    let control_evidence = structure.get("display_math_controls");
    let ambiguous = control_evidence.is_some_and(|value| !value.is_array());
    let math=SourceMath::new(structure);
    let mut equations = BTreeMap::new();
    let mut pending = Vec::new();
    for block in structure["blocks"].as_array().into_iter().flatten().filter(|block| block["kind"] == "equation") {
        if let Some((id, body)) = (!ambiguous).then(|| block["id"].as_str()
            .zip(block["text"].as_str().and_then(|raw| math.display(raw)))).flatten()
        {
            equations.insert(id, body);
        } else {
            pending.push(json!({"id":block["id"],"locator":block["locator"],
                "reason":if ambiguous {"unresolved_math_context"} else {"unsupported_display_math"}}));
        }
    }
    let bibtex = &structure["bibtex_evidence"];
    (render_source_markdown(structure, tables, &equations,&math),
        json!({"converted_display_math":equations.len(),"pending_display_math":pending,
            "bibtex_evidence_count":bibtex["entries"].as_object().map(serde_json::Map::len),
            "pending_bibtex":bibtex["pending"],"pending_bibtex_commands":bibtex["pending_commands"],
            "pending_bibliography_declarations":bibtex["pending_declarations"],"unsupported_bibtex_members":bibtex["unsupported_members"]}))
}

pub(crate) use objects::check_structure_with_diagrams;
pub(crate) fn section_checks(source:&Value,rendering:&Value,delivery:&Value,raw:&str,inv:&crate::inventory::Inventory)->Vec<Value>{
    objects::check_section_calls(source,rendering,delivery,raw,inv)
}
fn path_text_source(binding:&Value)->Result<PathBuf>{
    crate::path(&binding["path"])
}
fn write_new(directory:&Path,name:&str,bytes:&[u8])->Result<Value>{
    let p=directory.join(name);
    crate::pipeline::publish(&p, bytes)?;
    let b=check_ledger::bind_file(&p)?;
    ensure!(b["sha256"]==files::digest(bytes),"TeX evidence changed after publication");Ok(b)
}

#[cfg(test)]
mod tests{
    use std::io::Write;
    use super::*;
    #[test]
    fn simple_italic_text_preserves_formula_bytes() {
        let controls = BTreeSet::from(["textit"]);
        let raw = r"\[x\textit{ is regular}\]";
        assert_eq!(display_body(raw, &controls).unwrap(), r"x\textit{ is regular}");
        assert!(display_body(raw, &BTreeSet::new()).is_none());
        assert!(display_body(r"\[x\textit{\bf text}\]", &controls).is_none());
        let edited = "\\documentclass{article}\n\\DeclareTextFontCommand{\\textit}{\\bfseries}\n\\begin{document}\n\\[x\\textit{regular}\\]\n\\end{document}";
        assert_eq!(source_assembly_scaffold(&parse("main.tex", edited).unwrap(), &Value::Null).1["converted_display_math"], 0);
        let edited = edited.replace(r"\DeclareTextFontCommand{\textit}{\bfseries}", r"\renewcommand{\itshape}{\upshape}");
        assert_eq!(source_assembly_scaffold(&parse("main.tex", &edited).unwrap(), &Value::Null).1["converted_display_math"], 0);
    }
    #[test]
    fn source_table_fragments_preserve_merged_headers_and_values() {
        let raw = r"\caption{Results}
\begin{tabular}{lcc}
Label & \multicolumn{2}{c}{Original values}\\*[2pt]
Scale & 1 & $2^3$\\
\end{tabular}";
        let mut table = json!({"kind":"table","raw":raw,"environment":"tabular","line_start":2,"line_end":5});
        objects::annotate(&mut table, 1);
        let report = source_table_fragments(&json!({"tables":[table]}));
        assert_eq!(report["pending"], json!([]));
        assert_eq!(report["table_delivery"]["tbl-1"]["source_tables"], json!([1]));
        let markdown = report["fragments"][0]["markdown"].as_str().unwrap();
        let book = crate::inventory::inspect(markdown).unwrap();
        assert_eq!(book.rich_tables.len(), 1);
        let data = &book.rich_tables[0].1;
        assert_eq!(data["title"], "Table 1. Results");
        assert_eq!(data["columns"][1]["name"], "Original values");
        assert_eq!(data["merges"][0]["end"], "header.c_000003");
        assert_eq!(data["rows"][0]["cells"]["c_000001"], "Scale");
        assert_eq!(data["rows"][0]["cells"]["c_000003"], "$2^3$");
        table["raw"] = json!(format!("{raw}\n{raw}"));
        let report = source_table_fragments(&json!({"tables":[table]}));
        assert_eq!(report["fragments"], json!([]));
        assert_eq!(report["pending"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn wraps_mayer_style_tex_prose_without_removing_real_boundaries() {
        let source = "The functorial\nconstruction of the\npath complex.\n\nA new paragraph.";
        assert_eq!(unfold_prose(source), "The functorial construction of the path complex.\n\nA new paragraph.");
        assert_eq!(unfold_prose("See 10\\% and\n\\ref{sec:waves}.\n% comment\nA sentence."),
            "See 10\\% and \\ref{sec:waves}.\n% comment\nA sentence.");
        let authors = "[Dilan Karaguler](mailto:d@example.org)${}^{1,\\ast}$";
        assert!(redundant_correspondence("Corresponding author: [d@example.org](mailto:d@example.org)", authors));
        assert!(!redundant_correspondence("Corresponding author: d@example.org. Code requests: e@example.org.", authors));
    }

    #[test]
    fn abstract_section_references_resolve_on_continuation_lines() {
        let source = adapt_ids(parse("paper.tex", r"\begin{document}
\begin{abstract}
See \ref{sec:waves}.
\end{abstract}
\section{Waves}\label{sec:waves}
\end{document}").unwrap(), "main");
        let calls = source["section_calls"].as_array().unwrap();
        assert_eq!(calls.len(), 1);
        let origin = calls[0]["origin_block"].as_str().unwrap();
        let target = calls[0]["target_block"].as_str().unwrap();
        let note = format!("## Abstract <!-- {origin} -->\n\nIntro.\nSee [§1](#Waves).\n\n## Waves <!-- {target} -->\n");
        let check = |note: &str| section_checks(&source, &Value::Null, &Value::Null, note,
            &crate::inventory::inspect(note).unwrap());
        assert_eq!(check(&note)[0]["status"], "pass");
        assert_eq!(check(&note.replace("[§1](#Waves)", "§1"))[0]["status"], "fail");
    }

    #[test]
    fn gg16_section_occurrences_are_distinct_and_require_actual_links(){
        let source=adapt_ids(parse("paper.tex",r"\section{Waves}\label{sec:waves}
See \ref{sec:waves}, then \ref{sec:waves}. % \ref{sec:waves}
").unwrap(),"main");
        let calls=source["section_calls"].as_array().unwrap();
        assert_eq!(calls.len(),2);
        assert_ne!(calls[0]["id"],calls[1]["id"]);
        let origin=calls[0]["origin_block"].as_str().unwrap();
        for title in ["1 Waves","1 波浪"] {
            let note=format!("## {title}\n<!-- {origin} --> [§1](<#{title}>) and [§1](<#{title}>)\n");
            let mut delivery=json!({"headings":{},"calls":{}});
            for c in calls {
                delivery["headings"][c["target_block"].as_str().unwrap()]=json!(1);
                delivery["calls"][c["id"].as_str().unwrap()]=json!(2);
            }
            let check=|text:&str|section_checks(&source,&Value::Null,&delivery,text,&crate::inventory::inspect(text).unwrap());
            assert!(check(&note).iter().all(|r|r["status"]=="pass"));
            let mut stable=delivery.clone();
            stable["headings"][calls[0]["target_block"].as_str().unwrap()]=json!({"contains":format!("## {title}")});
            for c in calls {stable["calls"][c["id"].as_str().unwrap()]=json!({"contains":" and "});}
            let shifted=format!("\u{feff}intro\r\n\r\n{}",note.replace('\n',"\r\n"));
            assert!(section_checks(&source,&Value::Null,&stable,&shifted,&crate::inventory::inspect(&shifted).unwrap())
                .iter().all(|r|r["status"]=="pass"));
            assert!(check(&note.replacen(&format!("[§1](<#{title}>)"),"§1",1)).iter().any(|r|r["status"]=="fail"));
        }
    }

    #[test]
    fn repeated_link_selectors_resolve_within_their_source_blocks() {
        let source = json!({
            "blocks": [{"id":"b1","kind":"paragraph"},{"id":"b2","kind":"paragraph"}],
            "section_calls": [
                {"id":"first","origin_block":"b1","target_block":"b3"},
                {"id":"second","origin_block":"b2","target_block":"b3"}
            ]
        });
        let delivery = json!({"calls":{
            "first":{"contains":"[Section 3](#Waves)"},
            "second":{"contains":"[Section 3](#Waves)"}
        }});
        let draft = "<!-- b1 --> See [Section 3](#Waves).\n\n<!-- b2 --> See [Section 3](#Waves).\n\n## Waves <!-- b3 -->\n";
        let check = |text| section_checks(&source, &Value::Null, &delivery, text,
            &crate::inventory::inspect(text).unwrap());
        assert!(check(draft).iter().all(|row| row["status"] == "pass"));
        let missing = draft.replacen("[Section 3](#Waves)", "Section 3", 1);
        let rows = check(&missing);
        assert_eq!(rows[0]["status"], "fail");
        assert_eq!(rows[1]["status"], "pass");
        assert_eq!(check(&draft.replace("<!-- b1 --> ", ""))[0]["status"], "fail");
        let mut lines = delivery.clone();
        lines["calls"]["first"] = json!(1);
        let no_marker = draft.replace("<!-- b1 --> ", "");
        assert_eq!(section_checks(&source, &Value::Null, &lines, &no_marker,
            &crate::inventory::inspect(&no_marker).unwrap())[0]["status"], "fail");
        lines["calls"]["first"] = json!(3);
        assert_eq!(section_checks(&source, &Value::Null, &lines, draft,
            &crate::inventory::inspect(draft).unwrap())[0]["status"], "fail");
    }
    #[test]
    fn section_calls_resolve_the_actual_marked_heading_with_repeated_leaf_names() {
        let source=json!({"section_calls":[{"id":"left","origin_block":"intro","target_block":"first-leaf"},
            {"id":"right","origin_block":"intro","target_block":"second-leaf"}]});
        let draft="<!-- intro --> [[#Alpha#Results|first]] and [[#Beta#Results|second]].\n\n## Alpha\n\n### Results <!-- first-leaf -->\n\n## Beta\n\n### Results <!-- second-leaf -->\n";
        let check=|s:&str,delivery:&Value|section_checks(&source,&Value::Null,delivery,s,&crate::inventory::inspect(s).unwrap());
        assert!(check(draft,&Value::Null).iter().all(|row|row["status"]=="pass"));
        for replacement in ["Beta#Results","Results","Missing#Results"] {
            let broken=draft.replace("[[#Alpha#Results|first]]",&format!("[[#{replacement}|first]]"));
            assert_eq!(check(&broken,&Value::Null)[0]["status"],"fail");
        }
        let unique=draft.replace("Alpha#Results|first","Unique|first").replace("Results <!-- first-leaf","Unique <!-- first-leaf");
        assert!(check(&unique,&Value::Null).iter().all(|row|row["status"]=="pass"));
        assert_eq!(check(draft,&json!({"headings":{"first-leaf":9}}))[0]["status"],"fail");
    }
    #[test]
    fn parses_sections_equations_tables_and_references(){
        let text=r#"\documentclass{article}
\begin{document}
\section{Introduction}
We cite \cite{alpha,beta} and see Fig.~\ref{fig:one}.

\begin{equation}\label{eq:one}
E = mc^2
\end{equation}

\begin{table}
\begin{tabular}{cc}
a & b \\
\end{tabular}
\end{table}

\begin{figure}
\includegraphics[width=\linewidth]{figs/one.pdf}
\end{figure}

\bibitem{alpha} Alpha.
\end{document}
"#;
        let p=parse("main.tex",text).unwrap();
        let kinds:Vec<_>=p["blocks"].as_array().unwrap().iter().map(|b|b["kind"].as_str().unwrap()).collect();
        assert!(kinds.contains(&"section"));
        assert!(kinds.contains(&"equation"));
        assert!(kinds.contains(&"table"));
        assert!(kinds.contains(&"figure"));
        assert_eq!(p["equations"].as_array().unwrap().len(),1);
        assert!(p["citations"].as_array().unwrap().contains(&json!("alpha")));
        assert!(p["graphics"].as_array().unwrap().contains(&json!("figs/one.pdf")));
        assert_eq!(p["blocks"][1]["locator"]["part"],"main.tex");
    }
    #[test]
    fn scaffold_converts_only_supported_unnumbered_display_wrappers() {
        let tex = r"\begin{document}
\section{Introduction}
\[a+b\]

$$
c+d
$$

\begin{equation*}
e=f
\end{equation*}

\begin{displaymath}
g=h
\end{displaymath}

\begin{equation}
x=y
\end{equation}

\[z\tag{7}\]
\end{document}
";
        let structure = parse("main.tex", tex).unwrap();
        let (scaffold, report) = source_assembly_scaffold(&structure, &Value::Null);
        assert_eq!(report["converted_display_math"], 4);
        assert_eq!(report["pending_display_math"].as_array().unwrap().len(), 2);
        for formula in ["a+b", "c+d", "e=f", "g=h"] {
            assert!(scaffold.contains(&format!("$$\n{formula}\n$$")));
        }
        assert!(scaffold.contains("\\begin{equation}\nx=y\n\\end{equation}"));
        assert!(scaffold.contains("\\[z\\tag{7}\\]"));
        assert!(render_clean_markdown(&structure).contains("\\[a+b\\]"));
        for raw in [r"$$x=y \eqno(7)$$", r"\[x\label{eq:x}\]", r"\[\begin{tikzcd}x\end{tikzcd}\]", r"\[x\\]", r"\[x % \]", r"\[x^{2\]", r"\[x\(y\)\]"] {
            assert!(display_body(raw, &BTreeSet::new()).is_none(), "{raw}");
        }
        let (draft, report) = source_assembly_scaffold(&parse("main.tex", "\\begin{document}\n\\[ unfinished\n").unwrap(), &Value::Null);
        assert!(draft.contains("\\[ unfinished"));
        assert_eq!(report["pending_display_math"].as_array().unwrap().len(), 1);
        let broken = "\\begin{document}\n\\[x^{2\\]\n\\[x\\(y\\)\\]\n\\end{document}\n";
        let (_, report) = source_assembly_scaffold(&parse("main.tex", broken).unwrap(), &Value::Null);
        assert_eq!(report["pending_display_math"].as_array().unwrap().len(), 2);
        let macros = "\\renewcommand{\\vec}[1]{\\mathbf{#1}}\n\\begin{document}\n\\[\\vec{x}=x\\]\n\\[x=y\\refstepcounter{equation}\\]\n\\end{document}\n";
        let (_, report) = source_assembly_scaffold(&parse("main.tex", macros).unwrap(), &Value::Null);
        assert_eq!(report["pending_display_math"].as_array().unwrap().len(), 2);
        let escaped_close = "\\begin{document}\n\\[\na\\\\]\n+b\n\\]\n\\end{document}\n";
        let parsed = parse("main.tex", escaped_close).unwrap();
        assert_eq!(parsed["equations"].as_array().unwrap().len(), 1);
        let (scaffold, report) = source_assembly_scaffold(&parsed, &Value::Null);
        assert!(scaffold.contains("\\[\na\\\\]\n+b\n\\]"));
        assert_eq!(report["pending_display_math"][0]["locator"]["line_end"], 5);
        let dollar_overlap = "\\begin{document}\n$$100\\$$$\nNext paragraph.\n\\end{document}\n";
        let parsed = parse("main.tex", dollar_overlap).unwrap();
        assert_eq!(parsed["equations"][0]["line_end"], 2);
        assert!(parsed["blocks"].as_array().unwrap().iter()
            .any(|block| block["kind"] == "paragraph" && block["text"] == "Next paragraph."));
        let real_inline = "\\begin{document}\nWe have \\begin{equation}\nx=y\n\\end{equation}\n\\end{document}\n";
        let parsed = parse("main.tex", real_inline).unwrap();
        assert_eq!(parsed["equations"].as_array().unwrap().len(), 1);
        let (_, report) = source_assembly_scaffold(&parsed, &Value::Null);
        assert_eq!(report["pending_display_math"].as_array().unwrap().len(), 1);
        let inline_example = "\\begin{document}\nExample: \\verb|\\begin{equation*}|\n\nNext paragraph.\n\\end{document}\n";
        let parsed = parse("main.tex", inline_example).unwrap();
        assert!(parsed["equations"].as_array().unwrap().is_empty());
        assert!(parsed["blocks"].as_array().unwrap().iter()
            .any(|block| block["kind"] == "paragraph" && block["text"] == "Next paragraph."));
    }

    #[test]
    fn scaffold_preserves_standard_math_commands_and_reports_overridden_or_unknown_commands() {
        let tex = r"\documentclass{article}
\usepackage{amsmath,amssymb}
\renewcommand{\vec}[1]{\mathbf{#1}}
\begin{document}
\[ \frac{\partial x}{\partial t} \in \Omega \]
\[ \left\{\alpha\right\} \]
\[ \vec{x} \]
\[ \custom{x} \]
\end{document}
";
        let structure = parse("main.tex", tex).unwrap();
        let (scaffold, report) = source_assembly_scaffold(&structure, &Value::Null);
        assert_eq!(report["converted_display_math"], 2);
        assert_eq!(report["pending_display_math"].as_array().unwrap().len(), 2);
        assert!(scaffold.contains("$$\n\\frac{\\partial x}{\\partial t} \\in \\Omega\n$$"));
        assert!(scaffold.contains("$$\n\\left\\{\\alpha\\right\\}\n$$"));
        assert!(scaffold.contains("\\[ \\vec{x} \\]"));
        let ambiguous = tex.replace("\\usepackage{amsmath,amssymb}", "\\usepackage{customstyle}");
        let (_, report) = source_assembly_scaffold(&parse("main.tex", &ambiguous).unwrap(), &Value::Null);
        assert_eq!(report["converted_display_math"], 0);
        let dynamic = tex.replace("\\renewcommand{\\vec}[1]{\\mathbf{#1}}", "\\let\\frac\\sqrt");
        let (_, report) = source_assembly_scaffold(&parse("main.tex", &dynamic).unwrap(), &Value::Null);
        assert_eq!(report["converted_display_math"], 0);
        let numbered_alias = r"\renewcommand{\displaymath}{\equation}
\renewcommand{\enddisplaymath}{\endequation}
\begin{document}
\begin{displaymath}x=y\end{displaymath}
\end{document}
";
        let (scaffold, report) = source_assembly_scaffold(&parse("main.tex", numbered_alias).unwrap(), &Value::Null);
        assert_eq!(report["converted_display_math"], 0);
        assert!(scaffold.contains(r"\begin{displaymath}x=y\end{displaymath}"));
        for override_source in [r"\RenewDocumentCommand{\vec}{m}{\mathbf{#1}}", r"\RenewCommandCopy{\alpha}{\hat}",
            r#"\DeclareMathAccent{\foo}{\mathalpha}{operators}{"10}"#, r"\mathchardef\alpha=1", r"\everydisplay{\eqno(7)}",
            r"\renewenvironment{equation*}{\[}{\]}", r"^^5cdef^^5calpha{X}"]
        {
            let source = format!("{override_source}\n\\begin{{document}}\n\\[\\alpha\\]\n\\begin{{equation*}}\nx=y\n\\end{{equation*}}\n\\end{{document}}\n");
            let (_, report) = source_assembly_scaffold(&parse("main.tex", &source).unwrap(), &Value::Null);
            assert_eq!(report["converted_display_math"], 0);
            assert_eq!(report["pending_display_math"][0]["reason"], "unresolved_math_context");
        }
        let invisible = r"% \def\alpha{X}
\begin{document}
\verb|\def\alpha{Y}|
\begin{verbatim}
\def\alpha{Z}
\end{verbatim}
\[\alpha\]
\end{document}
\def\alpha{trailer}
";
        let (_, report) = source_assembly_scaffold(&parse("main.tex", invisible).unwrap(), &Value::Null);
        assert_eq!(report["converted_display_math"], 1);
        let macro_with_end = r"\newcommand{\finishpaper}{\end{document}}
\iffalse\end{document}\fi
\renewcommand{\vec}[1]{\mathbf{#1}}
\begin{document}
\[\vec{x}\]
\[\alpha\]
\end{document}
";
        let (_, report) = source_assembly_scaffold(&parse("main.tex", macro_with_end).unwrap(), &Value::Null);
        assert_eq!(report["converted_display_math"], 1);
        assert_eq!(report["pending_display_math"].as_array().unwrap().len(), 1);
        let html_redefinition = tex.replace(r"\renewcommand{\vec}[1]{\mathbf{#1}}", r"<!-- \renewcommand{\vec}[1]{\mathbf{#1}} -->");
        let (_, report) = source_assembly_scaffold(&parse("main.tex", &html_redefinition).unwrap(), &Value::Null);
        assert_eq!(report["converted_display_math"], 2);
        let macro_literal = tex.replace(r"\renewcommand{\vec}[1]{\mathbf{#1}}", r"\newcommand{\showbegin}{\begin{verbatim}}
\renewcommand{\vec}[1]{\mathbf{#1}}
\newcommand{\showend}{\end{verbatim}}");
        let (_, report) = source_assembly_scaffold(&parse("main.tex", &macro_literal).unwrap(), &Value::Null);
        assert_eq!(report["converted_display_math"], 0);
        let mut fake = parse("main.tex", "\\[x\\tag{1}\\]\n").unwrap();
        fake["display_math_controls"] = json!(["tag"]);
        let (_, report) = source_assembly_scaffold(&fake, &Value::Null);
        assert_eq!(report["converted_display_math"], 0);
        assert!(display_body(r"\[^^5ctag{7}\]", &BTreeSet::from(["alpha"])).is_none());
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let work = tempfile::tempdir_in(root).unwrap();
        for member in ["graphics.cfg", "tikzlibrarycustom.code.tex"] {
            let archive = work.path().join(format!("{member}.zip"));
            let mut writer = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
            for (name, body) in [("main.tex",tex),(member,r"\renewcommand{\alpha}{X}")] {
                writer.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
                writer.write_all(body.as_bytes()).unwrap();
            }
            writer.finish().unwrap();
            let inspected = inspect(&archive,"main",None).unwrap();
            assert_eq!(inspected["display_math_controls"], Value::Null);
        }
    }

    #[test]
    fn scaffold_keeps_matrix_cells_and_delimiters_without_accepting_ambiguous_math() {
        let matrix = r"\widehat{T}=\begin{pmatrix}3&\bar\xi\\1+\xi&\kappa\end{pmatrix}\sqcup S";
        let tex = format!(r"\documentclass{{article}}
\usepackage{{amsmath}}
\begin{{document}}
\[{matrix}\]
\[\begin{{pmatrix}}a&b\end{{matrix}}\]
\[a\\b\]
\[\begin{{array}}{{cc}}a&b\end{{array}}\]
\[{{\begin{{matrix}}a}}{{b\end{{matrix}}}}\]
\[\begin{{matrix}}a\\[2pt b\end{{matrix}}\]
\end{{document}}");
        let structure = parse("main.tex", &tex).unwrap();
        let (scaffold, report) = source_assembly_scaffold(&structure, &Value::Null);
        assert_eq!(report["converted_display_math"], 1);
        assert_eq!(report["pending_display_math"].as_array().unwrap().len(), 5);
        assert!(scaffold.contains(&format!("$$\n{matrix}\n$$")));
        for pending in [r"\[\begin{pmatrix}a&b\end{matrix}\]", r"\[a\\b\]", r"\[\begin{array}{cc}a&b\end{array}\]"] {
            assert!(scaffold.contains(pending));
        }
        for command in [r"\renewcommand{\pmatrix}{\matrix}", r"\renewcommand{\endpmatrix}{\endmatrix\right]}",
            r"\renewcommand{\endmatrix}{\endarray}"]
        {
            let changed = tex.replacen(r"\usepackage{amsmath}", &format!("\\usepackage{{amsmath}}\n{command}"), 1);
            let (_, report) = source_assembly_scaffold(&parse("main.tex", &changed).unwrap(), &Value::Null);
            assert_eq!(report["converted_display_math"], 0);
        }
        let changed_delimiter = r"\usepackage{amsmath}
\renewcommand{\rvert}{]}
\begin{document}
\[\begin{vmatrix}a\end{vmatrix}\]
\end{document}";
        let (scaffold, report) = source_assembly_scaffold(&parse("main.tex", changed_delimiter).unwrap(), &Value::Null);
        assert_eq!(report["converted_display_math"], 0);
        assert!(scaffold.contains(r"\[\begin{vmatrix}a\end{vmatrix}\]"));
    }

    #[test]
    fn scaffold_preserves_single_pair_unnumbered_alignment_rows() {
        let raw = r"\begin{align*}
  a &= \frac{b}{c},\\
    &= d.
\end{align*}";
        let source = format!("\\documentclass{{article}}\n\\usepackage{{amsmath}}\n\\begin{{document}}\n{raw}\n\\end{{document}}\n");
        let (scaffold, report) = source_assembly_scaffold(&parse("main.tex", &source).unwrap(), &Value::Null);
        let body = raw.strip_prefix(r"\begin{align*}").unwrap().strip_suffix(r"\end{align*}").unwrap();
        assert!(scaffold.contains(&format!("$$\n\\begin{{aligned}}{body}\\end{{aligned}}\n$$")));
        assert_eq!(report["converted_display_math"], 1);
        for candidate in [raw.replace("a &=", "a &= b & c &="), raw.replace("d.", r"d. \tag{3}"),
            raw.replace(r"\\", r"\\[2pt]"), raw.replace("align*", "align"), raw.replace("a &=", "[t] &=")]
        {
            let original = source.replace(raw, &candidate);
            let (scaffold, report) = source_assembly_scaffold(&parse("main.tex", &original).unwrap(), &Value::Null);
            assert_eq!(report["converted_display_math"], 0);
            assert!(scaffold.contains(&candidate));
        }
        let changed = source.replace(r"\usepackage{amsmath}", "\\usepackage{amsmath}\n\\renewcommand{\\endalign}{\\endequation}");
        let (_, report) = source_assembly_scaffold(&parse("main.tex", &changed).unwrap(), &Value::Null);
        assert_eq!(report["converted_display_math"], 0);
    }

    #[test]
    fn source_arrow_array_preserves_nonempty_lines_only_with_proven_controls() {
        let array=r"    \begin{array}{ccc}
  A & \xrightarrow{d} & B \\

   & \downarrow{i} & \\
  C & \rightarrow & D \\
    \end{array}";
        let paper=format!("\\documentclass{{article}}\n\\usepackage{{amsmath}}\n\\begin{{document}}\n\\[\n{array}\n\\]\n\\end{{document}}");
        let parsed=parse("main.tex",&paper).unwrap();
        let (scaffold,report)=source_assembly_scaffold(&parsed,&Value::Null);
        assert_eq!(report["converted_display_math"],1);
        assert!(scaffold.contains(&array.replace("\n\n","\n")));
        for bad in [paper.replace("{ccc}","{c|c}"),paper.replace("{ccc}","{cc}"),paper.replace(r"\downarrow{i}","i"),
            paper.replace(r"\begin{document}",r"\renewcommand{\endarray}{x}\begin{document}"),
            paper.replace(r"\xrightarrow{d}",r"\custom{d}")] {
            let (_,r)=source_assembly_scaffold(&parse("main.tex",&bad).unwrap(),&Value::Null);
            assert_eq!(r["converted_display_math"],0,"{bad}");
        }
        let mut legacy=parsed; legacy["display_math_controls"].as_array_mut().unwrap().retain(|v| v!=ARROW_ARRAY);
        assert_eq!(source_assembly_scaffold(&legacy,&Value::Null).1["converted_display_math"],0);
    }

    #[test]
    fn simple_math_aliases_are_source_bound_and_apply_only_inside_math() {
        let doc=r"\documentclass{article}
\usepackage{amsmath,amsfonts}
\newcommand{\K}{\mathbb{K}}
\begin{document}
Literal \K and field $\textbf{Vec}_{\K}$.
\[
 T:\K \to \K^2
\]
\end{document}";
        let parsed=parse("main.tex",doc).unwrap();
        let (scaffold,r)=source_assembly_scaffold(&parsed,&Value::Null);
        assert_eq!(r["converted_display_math"],1);
        assert!(scaffold.contains(r"Literal \K and field $\textbf{Vec}_{\mathbb{K}}$"));
        assert!(scaffold.contains(r"T:\mathbb{K} \to \mathbb{K}^2"));
        let math=SourceMath::new(&parsed);
        assert!(math.inline(r"\Kappa").is_none());
        assert!(render_prose_styles(r"\verb|$\K$|",0,&math).contains(r"$\K$"));
        let table=parse("main.tex",&doc.replace(r"\end{document}",r"\begin{table}
\begin{tabular}{cc}
Field & Values \\
K & $\K^4$ \\
\end{tabular}
\end{table}
\end{document}")).unwrap();
        let fragments=source_table_fragments(&table);
        assert!(fragments["fragments"][0]["markdown"].as_str().unwrap().contains(r"\mathbb{K}^4"));
        for bad in [doc.replace("amsmath,amsfonts","amsmath"),doc.replace(r"\newcommand{\K}",r"\newcommand{\K}[1]"),
            doc.replace(r"\begin{document}","\\newcommand{\\K}{\\mathbb{Q}}\n\\begin{document}"),
            doc.replace(r"\begin{document}","\\begin{document}\n\\renewcommand{\\K}{\\mathbb{Z}}"),
            doc.replace(r"\newcommand{\K}{\mathbb{K}}",r"{\newcommand{\K}{\mathbb{K}}}"),
            doc.replace("amsmath,amsfonts","amsmath,amsfonts,customstyle")] {
            assert_eq!(source_assembly_scaffold(&parse("main.tex",&bad).unwrap(),&Value::Null).1["converted_display_math"],0,"{bad}");
        }
        let mut old=parsed; old.as_object_mut().unwrap().remove("math_aliases");
        assert_eq!(source_assembly_scaffold(&old,&Value::Null).1["converted_display_math"],0);
    }

    #[test]
    fn arrow_array_alias_uses_same_rendered_display_in_acceptance() {
        let paper=r"\documentclass{article}
\usepackage{amsmath,amsfonts}
\newcommand{\K}{\mathbb{K}}
\begin{document}
\[
    \begin{array}{ccc}
    \K & \xrightarrow{d} & B \\

    & \downarrow{i} & \\
    C & \rightarrow & D
    \end{array}
\]
\end{document}";
        let source=parse("main.tex",paper).unwrap();
        let (note,report)=source_assembly_scaffold(&source,&Value::Null);
        let pass=|s:&Value,n:&str| {
            let (checks,_)=objects::check_structure(s,n,&crate::inventory::inspect(n).unwrap());
            checks.iter().any(|v|v["code"]=="TEX_DIAGRAM" && v["status"]=="pass")
        };
        assert_eq!(report["converted_display_math"],1);
        assert!(note.contains(r"\mathbb{K}"));assert!(pass(&source,&note));
        for changed in [note.replace(r"\mathbb{K}",r"\mathbb{Q}"),note.replace(r"\rightarrow",r"\leftarrow"),
            note.replace(r"\xrightarrow{d}",r"\xrightarrow{d} & E"),note.replace(r"\end{array}",r"\end{array} + 1")] {
            assert!(!pass(&source,&changed));
        }
        let mut unsupported=source;unsupported.as_object_mut().unwrap().remove("math_aliases");
        assert!(!pass(&unsupported,&note));assert!(!pass(&unsupported,&note.replace(r"\mathbb{K}",r"\K")));
    }

    #[test]
    fn confirmed_tikzcd_rejects_active_raw_indented_displays_only() {
        let source=json!({"equations":[{"line_start":8,"numbering":"unnumbered",
            "diagram_tex":r"\begin{tikzcd}A \arrow[r] & B\end{tikzcd}"}]});
        let pass=|raw:&str|{
            let (checks,_)=objects::check_structure_with_diagrams(&source,raw,&crate::inventory::inspect(raw).unwrap(),&[8].into_iter().collect());
            checks.iter().any(|v|v["code"]=="TEX_DIAGRAM" && v["status"]=="pass")
        };
        for active in [r"\begin{tikzcd}X\end{tikzcd}", "$$\n    \\begin{tikzcd}X\\end{tikzcd}\n$$",
            r"Accuracy 95% before \begin{tikzcd}X\end{tikzcd}",r"Accuracy 95% before $\begin{tikzcd}X\end{tikzcd}$",
            "\\[\n\t\\begin{tikzcd}X\\end{tikzcd}\n    \\]", "$$\n    <!-- note --> \\begin{tikzcd}X\\end{tikzcd}\n$$",
            "$$\n    \\begin\n    {tikzcd}X\\end{tikzcd}\n$$"] {assert!(!pass(active),"{active}");}
        for hidden in ["$$\n    % \\begin{tikzcd}X\\end{tikzcd}\n$$","$$\n    <!-- \\begin{tikzcd} -->\n$$",
            "$$\n    \x60\\begin{tikzcd}\x60\n$$","$$\n    \\\\begin{tikzcd}\n$$",
            "~~~\r\n$$\r\n    \\begin{tikzcd}\r\n$$\r\n~~~\r\n",
            "    \\begin{tikzcd} outside any display"] {assert!(pass(hidden),"{hidden}");}
    }

    #[test]
    fn diagram_grid_numbering_and_correspondence_roundtrip(){
        let tex=r"\documentclass{article}
\usepackage{amsmath}
\begin{document}
\author{Writer\footnote{Corresponding author: \href{mailto:a@example.org}{a@example.org}}}
\[
\begin{array}{ccc} A & \xrightarrow{d} & B \\ C & \downarrow & D \end{array}
\]
\begin{tabular}{lccc}
 & \multicolumn{3}{c}{Group} \\
 & \multicolumn{2}{c}{Subgroup} & Last \\
 & A & B & C \\
\end{tabular}
\begin{tikzcd} X \arrow[r] & Y \end{tikzcd}
\end{document}";
        let src=parse("main.tex",tex).unwrap();
        assert_eq!(src["equations"].as_array().unwrap().len(),2);
        let table=&src["tables"][0];
        assert_eq!(table["merges"],json!([{"row_start":0,"row_end":0,"column_start":2,"column_end":4},{"row_start":1,"row_end":1,"column_start":2,"column_end":3}]));
        assert_eq!(table["numbering"],"unnumbered");
        assert!(table["original_number"].is_null());
        assert_eq!(table["navigation_index"],1);
        let candidate="---\n类型: 预印本\n---\n# Title\n\n[Writer](mailto:a@example.org)\n\n## 摘要\nA to B\n";
        let inv=crate::inventory::inspect(candidate).unwrap();
        let (checks,prompts)=objects::check_structure(&src,candidate,&inv);
        for code in ["TEX_DIAGRAM","CORRESPONDENCE_NOTE","SOURCE_TABLE_MISSING"]{assert!(checks.iter().any(|v|v["code"]==code&&v["status"]=="fail"),"{code} {checks:?}");}
        assert!(prompts.iter().any(|p|p["code"]=="TEX_DIAGRAM_REVIEW"));
        let note=candidate.replace("## 摘要","通讯作者：[邮箱](mailto:a@example.org)\n\n## 摘要");
        let note=format!("{note}\n$$\n{}\n$$\n",src["equations"][0]["diagram_tex"].as_str().unwrap());
        let (ok,_)=objects::check_structure(&src,&note,&crate::inventory::inspect(&note).unwrap());
        for code in ["TEX_DIAGRAM","CORRESPONDENCE_NOTE"]{assert!(ok.iter().any(|v|v["code"]==code&&v["status"]=="pass"),"{ok:?}");}
    }
    #[test]
    fn targz_source_extracts_main_tex_and_inputs(){
        let files=[("paper/main.tex",&b"\\documentclass{article}\\begin{document}\\input{part}\\end{document}"[..]),
            ("paper/part.tex",&b"\\section{Remote}\\begin{equation}a=b\\end{equation}"[..])];
        let mut tar=Vec::new();
        for(name,body)in files{
            let mut header=[0u8;512];
            header[..name.len()].copy_from_slice(name.as_bytes());
            let size=format!("{:011o}",body.len());
            header[124..124+size.len()].copy_from_slice(size.as_bytes());
            header[156]=b'0';
            tar.extend_from_slice(&header);
            tar.extend_from_slice(body);
            tar.resize(tar.len().div_ceil(512)*512,0);
        }
        tar.extend_from_slice(&[0u8;1024]);
        let mut gz=Vec::new();
        let mut enc=flate2::write::GzEncoder::new(&mut gz,flate2::Compression::fast());
        enc.write_all(&tar).unwrap();enc.finish().unwrap();
        let dir=tempfile::tempdir().unwrap();let p=dir.path().join("source.tar.gz");fs::write(&p,gz).unwrap();
        let r=inspect(&p,"arxiv",None).unwrap();
        assert_eq!(r["main_file"],"paper/main.tex");
        assert!(r["blocks"].as_array().unwrap().iter().any(|b|b["text"].as_str().unwrap().contains("Remote")));
    }
    #[test]
    fn detects_arxiv_id_and_expands_bbl_and_plain_gz(){
        let item=json!({"raw":{"data":{"DOI":"10.48550/arXiv.2611.26982","url":"https://arxiv.org/abs/2611.26982v1"}}});
        assert_eq!(detect_arxiv_id(&item,None).as_deref(),Some("2611.26982"));
        assert_eq!(detect_arxiv_id(&json!("2501.01234v2"),None).as_deref(),Some("2501.01234v2"));
        assert_eq!(detect_arxiv_id(&json!({"title":"No arxiv"}),Some("preprint header")),None);

        let tex=concat!(
            "\\documentclass{article}\\title{Sample Paper}\n",
            "\\begin{document}\n",
            "\\begin{abstract}First sentence.\nSecond sentence.\\end{abstract}\n",
            "\\section{Intro}We compare methods~\\cite{refA}.\n",
            "\\section*{Code Availability}Public repo.\n",
            "\\bibliography{sample}\n",
            "\\end{document}\n"
        );
        let mut gz=Vec::new();
        let mut enc=flate2::write::GzEncoder::new(&mut gz,flate2::Compression::fast());
        enc.write_all(tex.as_bytes()).unwrap();enc.finish().unwrap();
        let dir=tempfile::tempdir().unwrap();
        let p=dir.path().join("arxiv-2611.26982.eprint");
        fs::write(&p,gz).unwrap();
        let prep=prepare(&p,"main",&dir.path().join("out"),None).unwrap();
        assert!(prep["clean_markdown"]["path"].as_str().unwrap().ends_with("clean-source.md"));
        let md=fs::read_to_string(prep["clean_markdown"]["path"].as_str().unwrap()).unwrap();
        assert!(md.contains("# Sample Paper")&&md.contains("## Abstract")&&md.contains("## Intro"));
        assert!(md.contains("## Code Availability")&&!md.contains("\\section*{Code Availability}"),"{md}");

        // .tar.gz with .bbl expansion & multi-line \bibitem
        let bbl="\\cite{outside_bibliography}\n\\begin{thebibliography}{1}\n\\input{refs-part}\n\\end{thebibliography}\n";
        let entry = "\\bibitem[1]{refA} Author A.\nJournal 2025. See \\cite{bibliography_only}.\n";
        let mut tar=Vec::new();
        for (name,body) in [("main.tex",tex.as_bytes()),("main.bbl",bbl.as_bytes()),("refs-part.tex",entry.as_bytes())]{
            let mut h=[0u8;512];h[..name.len()].copy_from_slice(name.as_bytes());
            let sz=format!("{:011o}",body.len());h[124..124+sz.len()].copy_from_slice(sz.as_bytes());h[156]=b'0';
            tar.extend_from_slice(&h);tar.extend_from_slice(body);tar.resize(tar.len().div_ceil(512)*512,0);
        }
        tar.extend_from_slice(&[0u8;1024]);
        let mut gz2=Vec::new();
        let mut enc2=flate2::write::GzEncoder::new(&mut gz2,flate2::Compression::fast());
        enc2.write_all(&tar).unwrap();enc2.finish().unwrap();
        let p2=dir.path().join("bundle.eprint");fs::write(&p2,gz2).unwrap();
        let out2=dir.path().join("out2");
        let prep2=prepare(&p2,"main",&out2,None).unwrap();
        assert_eq!(prep2["references"].as_array().unwrap().len(),1);
        assert!(prep2["references"][0]["raw"].as_str().unwrap().contains("Journal 2025"));
        assert_eq!(prep2["citations"], json!(["refA"]));

        // Idempotent offline fetch reuse when already prepared
        let cached=fetch_and_prepare(&json!("2611.26982"),&out2,"main",None,10,true).unwrap();
        assert_eq!(cached["status"],"ok");
        assert_eq!(cached["counts"]["references"],1);
    }
    #[test]
    fn citation_expansion_ignores_literal_and_commented_inputs() {
        let main = r"\begin{document}
\verb|\input{ghost}|
\\input{ghost}
<!-- 考查 \input{ghost}
still a comment -->
% \input{ghost}
\begin{verbatim}
\input{section}
\end{verbatim}
\iffalse\input{section}\fi
\input{section}
\input{main.bbl}
\end{document}
";
        let files = BTreeMap::from([("main.tex".to_owned(), main.to_owned()),
            ("section.tex".to_owned(), r"\section{Visible \cite{kept}}".to_owned()),
            ("ghost.tex".to_owned(), "example\n\\section{Hidden \\cite{ghost}}".to_owned()),
            ("main.bbl".to_owned(), r"\cite{bibliography_only}".to_owned())]);
        let mut seen = BTreeSet::new();
        let expanded = expand_inputs("main.tex", main, &files, &mut seen, 0, false).unwrap();
        assert!(!seen.contains("ghost.tex"));
        let parsed = parse("main.tex", &expanded).unwrap();
        assert_eq!(parsed["citations"], json!(["kept"]));
        assert_eq!(parsed["pending_citation_commands"], json!([]));
    }

    #[test]
    fn archive_bibliography_preserves_only_unambiguous_cited_entry_evidence() {
        use zip::write::SimpleFileOptions;
        let tex = "\\documentclass{article}\n\\title{Paper \\citep[see]{title_only}}\n\\begin{document}\n\\cite{unique} and \\cite{duplicate,absent}\n\\bibliography{refs,more}\n\\end{document}\n";
        let entry = "@article{unique,\n  title={A {Nested} Title},\n}\n";
        let refs = format!("% 非 ASCII\n{entry}@article\n{{duplicate,title={{First}}}}\n@comment{{\n@article{{absent,title={{Ignored}}}}\n}}\n");
        let dir = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()).unwrap();
        let archive = dir.path().join("paper.zip");
        let mut writer = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
        for (path, text) in [("main.tex", tex), ("refs.bib", refs.as_str()),
            ("more.bib", "@article{duplicate,title={Second}}\n"), ("unselected.bib", "@article{absent,title={Third}}\n")]
        {
            writer.start_file(path, SimpleFileOptions::default()).unwrap();
            writer.write_all(text.as_bytes()).unwrap();
        }
        writer.finish().unwrap();
        let inspected = inspect(&archive, "main", None).unwrap();
        assert_eq!(inspected["citations"], json!(["absent", "duplicate", "title_only", "unique"]));
        assert_eq!(inspected["pending_citation_commands"], json!([]));
        let evidence = &inspected["bibtex_evidence"];
        assert_eq!(evidence["entries"]["unique"]["raw"], entry.trim_end());
        assert_eq!(evidence["entries"]["unique"]["member"], "refs.bib");
        let row = &evidence["entries"]["unique"];
        let start = row["decoded_byte_start"].as_u64().unwrap() as usize;
        let end = row["decoded_byte_end"].as_u64().unwrap() as usize;
        assert_eq!(&refs[start..end], entry.trim_end());
        assert_eq!(evidence["pending"], json!([
            {"key":"absent","reason":"entry_not_resolved"}, {"key":"duplicate","reason":"ambiguous_entry"},
            {"key":"title_only","reason":"entry_not_resolved"}
        ]));
        assert!(inspected["references"].as_array().unwrap().is_empty());
        let (_, report) = source_assembly_scaffold(&inspected, &Value::Null);
        assert_eq!(report["bibtex_evidence_count"], 1);
        let scan = bibliography_commands(r"\documentclass{article}
\title{Paper \citep[see][p. 5]{title}}
\newcommand{\demo}{\cite{uninvoked}}
\cite{a} and \cite{b}
\footcite{needs_review}
% \cite{comment}
% <!--
<!-- coverage 80% --> \cite{after_html}
<!-- \cite{html} \bibliography{html} -->
\verb|\cite{verb}| \\cite{escaped}
\begin{verbatim}
\cite{verbatim}
\end{verbatim}
\begin{comment}
\cite{comment_environment}
\end{comment}
\iffalse\cite{false_branch}\fi
\demo
\CITE{uppercase}
\bibliography{refs,missing,/refs}
\end{document}
\cite{trailer}
");
        assert_eq!(scan.keys.into_iter().collect::<Vec<_>>(), ["a", "after_html", "b", "title"]);
        assert_eq!(scan.pending, ["footcite", "demo", "CITE"]);
        let tex = tex.replace("refs,more", "refs,missing,/refs");
        let files = BTreeMap::from([("main.tex".to_owned(), tex.clone()), ("refs.bib".to_owned(), refs)]);
        let evidence = cited_bibtex("main.tex", &files);
        assert_eq!(evidence["entries"], json!({}));
        assert_eq!(evidence["pending_declarations"].as_array().unwrap().len(), 2);
        let mut duplicate = fs::read(&archive).unwrap();
        for index in 0..=duplicate.len() - "more.bib".len() {
            if &duplicate[index..index + 8] == b"more.bib" {
                duplicate[index..index + 8].copy_from_slice(b"refs.bib");
            }
        }
        assert!(zip_files(&duplicate).unwrap_err().to_string().contains("Duplicate"));
    }

    #[test]
    fn decodes_gbk_tex_and_zip_sources_without_mojibake(){
        use zip::write::SimpleFileOptions;
        let dir=tempfile::tempdir().unwrap();
        let src="\\documentclass{article}\n\\begin{document}\n\\section{海洋内波动力学的非线性数值模拟}\n本文研究不同层结下内孤立波的能量耗散特征。\n\\end{document}\n";
        let (gbk,_,err)=encoding_rs::GB18030.encode(src);
        assert!(!err);

        let tex_path=dir.path().join("gbk-paper.tex");
        fs::write(&tex_path,&gbk).unwrap();
        let r=inspect(&tex_path,"gbk",None).unwrap();
        let joined:String=r["blocks"].as_array().unwrap().iter().filter_map(|b|b["text"].as_str()).collect::<Vec<_>>().join("\n");
        assert!(joined.contains("海洋内波动力学的非线性数值模拟"),"{joined}");
        assert!(!crate::mojibake::analyze_text(&joined).is_garbled);

        let zip_path=dir.path().join("gbk-paper.zip");
        {
            let f=fs::File::create(&zip_path).unwrap();
            let mut z=zip::ZipWriter::new(f);
            z.start_file("main.tex",SimpleFileOptions::default()).unwrap();
            z.write_all(&gbk).unwrap();
            z.finish().unwrap();
        }
        let rz=inspect(&zip_path,"gbkzip",None).unwrap();
        let zjoined:String=rz["blocks"].as_array().unwrap().iter().filter_map(|b|b["text"].as_str()).collect::<Vec<_>>().join("\n");
        assert!(zjoined.contains("内孤立波的能量耗散特征"),"{zjoined}");
        assert!(!crate::mojibake::analyze_text(&zjoined).is_garbled);
    }
}
