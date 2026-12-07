//! Actual visible object inventory for the read-only mechanical audit.
use crate::{grid,properties,syntax,validate};
use anyhow::Result;
use regex::Regex;
use serde_json::{json,Value};
use std::{collections::{BTreeMap,HashMap},sync::OnceLock};
fn compile_rx(pat:&str)->Regex{Regex::new(pat).expect("inventory regex")}
macro_rules! rx{($pat:expr)=>{{static RE:OnceLock<Regex>=OnceLock::new();RE.get_or_init(||compile_rx($pat))}}}
#[derive(Default,Debug)]
pub struct Inventory{
    pub bibliography_anchors:BTreeMap<String,usize>,
    pub anchors:BTreeMap<String,usize>,pub counts:BTreeMap<String,usize>,pub dimensions:BTreeMap<String,Value>,
    pub resources:Vec<(String,usize,&'static str)>,pub targets:Vec<(&'static str,String,usize)>,
    pub unparsed_embeds:Vec<(usize,usize)>,
    pub headings:HashMap<String,usize>,pub events:BTreeMap<usize,Vec<(&'static str,usize)>>,
    heading_lines:HashMap<String,usize>,
    pub grid_findings:Vec<grid::GridFinding>,
    pub rich_tables:Vec<(usize,Value)>,
    pub section_mentions:Vec<(usize,String)>,
}
impl Inventory{
    fn record_heading(&mut self,name:String,line:usize){
        *self.headings.entry(name.clone()).or_default()+=1;
        self.heading_lines.entry(name).or_insert(line);
    }
    pub(crate) fn unique_heading_line(&self,name:&str)->Option<usize>{
        self.heading_lines.get(name).copied().filter(|_|self.headings.get(name)==Some(&1))
    }
    fn event(&mut self,kind:&'static str,start:usize,end:usize){self.events.entry(end).or_default().push((kind,start));}
    fn count(&mut self,kind:&str){*self.counts.entry(kind.into()).or_default()+=1;}
    fn scan_links(&mut self,line:&str,number:usize){
        let(line,_)=validate::mask_comments(line,None);
        let visible=validate::mask_delimited(&validate::mask_delimited(&line,'\x60'),'$');
        let line_offsets = syntax::Offsets::new(&line);
        let visible_offsets = syntax::Offsets::new(&visible);
        // Masking preserves character positions, but can shrink UTF-8 byte offsets.
        let active = |at: usize| {
            let masked_at = visible_offsets.remap(&line_offsets, at);
            visible.as_bytes().get(masked_at) == line.as_bytes().get(at)
                && !syntax::escaped(&line, at)
        };
        let mut resources = Vec::new();
        let mut targets = Vec::new();
        for link in syntax::scan_links(&line).into_iter().filter(|l|active(l.start)){
            if link.image{resources.push((link.start,link.href.clone(),"markdown"));}
            let decoded=percent_encoding::percent_decode_str(&link.href).decode_utf8_lossy();
            if let Some(target)=decoded.strip_prefix("#^").filter(|s|rx!(r"^[A-Za-z0-9-]+$").is_match(s)){
                targets.push((link.start, "block", target.into()));
            }
            if link.href.starts_with('#')&&!decoded.starts_with("#^")&&!link.image{
                targets.push((link.start, "heading", decoded[1..].to_owned()));
            }
        }
        for cap in rx!(r"!\[\[([^\]\n|]+)(?:\|[^\]\n]*)?\]\]").captures_iter(&line){
            let start = cap.get(0).unwrap().start();
            if active(start){
                resources.push((start,cap[1].into(),"wiki"));
            }
        }
        resources.sort_unstable_by_key(|(start, _, _)| *start);
        for candidate in rx!(r"(?i)!\[|<(?:img|picture|video|audio|iframe|object|embed)\b").find_iter(&line) {
            let start = candidate.start();
            if active(start) && resources.binary_search_by_key(&start, |(at, _, _)| *at).is_err() {
                self.unparsed_embeds.push((number,line_offsets.index(start)+1));
            }
        }
        self.resources.extend(resources.into_iter().map(|(_, href, syntax)| (href, number, syntax)));
        for cap in rx!(r"\[\[#\^([A-Za-z0-9-]+)(?:\|[^\]\n]*)?\]\]").captures_iter(&line){
            let start = cap.get(0).unwrap().start();
            if active(start) { targets.push((start, "block", cap[1].into())); }
        }
        for cap in rx!(r"\[\[#([^|\]\n]+)(?:\|[^\]\n]*)?\]\]").captures_iter(&line){
            let start = cap.get(0).unwrap().start();
            if !cap[1].starts_with('^') && active(start) { targets.push((start, "heading", cap[1].into())); }
        }
        targets.sort_by_key(|(start, _, _)| *start);
        self.targets.extend(targets.into_iter().map(|(_, kind, target)| (kind, target, number)));
    }
}
pub(crate) fn visible(text:&str,keep_tables:bool)->Vec<String>{
    visible_lines(text,keep_tables).map(|(line,_)|line).collect()
}

/// Keep the original line only when indentation alone made it invisible.
/// Consumers can recognize an exact closing delimiter without treating
/// Markdown code, comments, or front matter as ordinary document content.
pub(crate) fn visible_lines(text:&str,keep_tables:bool)->impl Iterator<Item=(String,Option<&str>)> {
    scanned_lines(text,keep_tables,false)
}

/// Inside an active display, indentation is TeX whitespace. Markdown fences,
/// inline code, comments and front matter remain masked.
pub(crate) fn display_source_lines(text:&str)->impl Iterator<Item=String> + '_ {
    scanned_lines(text,false,true).map(|(line,_)|line)
}

fn scanned_lines(text:&str,keep_tables:bool,keep_indentation:bool)->impl Iterator<Item=(String,Option<&str>)> {
    let mut fenced:Option<(u8,usize,String)>=None;let mut comment=None;
    let mut front=text.strip_prefix('\u{feff}').unwrap_or(text).split('\n').next()
        .is_some_and(|s|s.trim_end_matches(['\r',' ','\t'])=="---");
    text.split('\n').enumerate().map(move |(index,line)|{
        if front {
            if index>0 && matches!(line.trim_end_matches(['\r',' ','\t']),"---"|"..."){front=false;}
            return (validate::blank(line),None);
        }
        if let Some((mark,width,language))=&fenced {
            let closing=validate::closing(line.trim_end_matches('\r'),*mark,*width);
            let shown=if language=="rich-table"&&keep_tables{line.to_owned()}else{validate::blank(line)};
            if closing{fenced=None;}
            return (shown,None);
        }
        let had_comment=comment.is_some();
        let (safe,next)=validate::mask_comments(line,comment);comment=next;
        if let Some((mark,width,language))=validate::fence(&safe){
            fenced=Some((mark,width,language.into()));
            return (if keep_tables&&language=="rich-table"{safe}else{validate::blank(&safe)},None);
        }
        if !keep_indentation && validate::indentation(line)>=4 {
            let indented=(!had_comment && comment.is_none() && safe==line && !safe.contains('\x60')).then_some(line);
            return (validate::blank(&safe),indented);
        }
        (validate::mask_delimited(&safe,'\x60'),None)
    })
}
fn strings<'a>(v:&'a Value,out:&mut Vec<&'a str>){
    match v{Value::String(s)=>out.push(s),Value::Array(a)=>for x in a{strings(x,out);},
        Value::Object(m)=>for x in m.values(){strings(x,out);},_=>{}}
}
pub fn inspect(text:&str)->Result<Inventory>{
    let text=text.trim_start_matches('\u{feff}');
    let text_owned;
    let text=if text.contains('\r'){
        text_owned=text.replace("\r\n","\n").replace('\r',"\n");
        text_owned.as_str()
    }else{text};
    let lines:Vec<_>=text.split('\n').collect();
    let visible=visible(text,false);let tables=self::visible(text,true);
    let mut inv=Inventory::default();
    let mut heading_stack = Vec::<(usize, String)>::new();
    for key in ["figures","equations","bibliography","tables","images"]{inv.counts.insert(key.into(),0);}
    let mut prior:Vec<(usize,String)>=vec![];let mut images=HashMap::new();
    let mut fence:Option<(u8,usize,usize)>=None;let mut equation=None;let mut bibliography=None;
    for(idx,(line,table_line))in visible.iter().zip(&tables).enumerate(){
        let number=idx+1;
        if let Some((mark,width,opening))=fence{
            if !validate::closing(table_line,mark,width){continue;}
            fence=None;inv.event("table",opening+1,number);
            // A malformed table has already been diagnosed by structural validation.
            let payload=lines[opening+1..idx].iter().map(|s|s.to_string()).collect::<Vec<_>>();
            let data=properties::parse_yaml(validate::rich_payload(&payload).as_bytes())?;
            if !data.is_object(){continue;}
            let sheets=if data["version"]==3{data["sheets"].as_array().map(|s|s.iter().collect::<Vec<_>>()).unwrap_or_default()}else{vec![&data]};
            if data["version"]==3{
                for key in ["title","footer"]{let mut values=vec![];strings(&data[key],&mut values);for v in values{inv.scan_links(v,opening+1);}}
            }
            let mut sizes=vec![];
            for sheet in sheets{
                if !sheet.is_object(){continue;}
                inv.grid_findings.extend(grid::check_merges(&format!("line {}",opening+1),None,sheet));
                let mut fields=vec![&sheet["title"],&sheet["footer"]];
                for (field,key)in[("columns","name"),("rows","cells")]{
                    if let Some(a)=sheet[field].as_array(){fields.extend(a.iter().filter(|x|x.is_object()).map(|x|&x[key]));}
                }
                for field in fields{let mut values=vec![];strings(field,&mut values);for v in values{inv.scan_links(v,opening+1);}}
                if let(Some(rows),Some(cols))=(sheet["rows"].as_array(),sheet["columns"].as_array()){
                    sizes.push(json!({"rows":rows.len(),"columns":cols.len()}));
                }
            }
            if let Some(anchor)=visible.get(idx+1).and_then(|s|validate::whole_anchor(s)){inv.dimensions.insert(anchor.into(),json!(sizes));}
            inv.rich_tables.push((opening+1,data));
            continue;
        }
        if let Some((mark,width,"rich-table"))=validate::fence(table_line){inv.count("tables");fence=Some((mark,width,idx));continue;}
        if line.trim()=="$$" || (equation.is_none() && validate::math_environment_open(line))
            || (equation.is_some() && validate::math_environment_close(line)){
            if let Some(start)=equation.take(){inv.count("equations");inv.event("formula",start,number);}else{equation=Some(number);}
            continue;
        }
        if equation.is_some(){continue;}
        if rx!(r"^ {0,3}\$\$.+\$\$[ \t]*$").is_match(line){inv.count("equations");inv.event("formula",number,number);continue;}
        let heading_line=line;
        let line=validate::mask_delimited(line,'$');
        let anchor=validate::anchor(&line);
        if let Some(id)=anchor{
            inv.anchors.insert(id.into(),number);
            if id.starts_with("fig-"){
                let standalone=validate::whole_anchor(&line).is_some();
                let cap=if standalone{prior.last().map(|(_,s)|s.as_str()).unwrap_or("")}
                    else{line.rfind(&format!("^{id}")).map(|p|line[..p].trim()).unwrap_or("")};
                let img=if standalone&&prior.len()>=2{prior[prior.len()-2].0}else{prior.last().map(|p|p.0).unwrap_or(0)};
                if !cap.trim().is_empty()&&validate::heading(cap).is_none(){
                    if let Some(&start)=images.get(&img){inv.count("figures");inv.event("figure",start,number);}
                }
            }
        }
        if let Some((level,title))=validate::heading(heading_line){
            inv.event(if level==1{"header"}else{"heading"},number,number);
            let title=rx!(r"\\([^\w\s])").replace_all(title,|c:&regex::Captures|c[1].to_owned()).into_owned();
            inv.record_heading(title.clone(),number);
            heading_stack.retain(|(parent, _)| *parent < level);
            if level > 1 {
                heading_stack.push((level, title.clone()));
                if heading_stack.len() > 1 {
                    let path = heading_stack.iter().map(|(_, title)| title.as_str()).collect::<Vec<_>>().join("#");
                    inv.record_heading(path,number);
                }
            }
            if bibliography.is_some_and(|b|level<=b){bibliography=None;}
            if validate::bibliography_heading(&title){bibliography=Some(level);}
        }else if rx!(r"^ {0,3}(?:-{3,}|\*{3,}|_{3,})[ \t]*$").is_match(&line){bibliography=None;}
        else if bibliography.is_some()&&validate::entry(&line).is_some(){
            inv.count("bibliography");
            if let Some(id) = anchor.filter(|id| validate::citation_preview_anchor(id).is_some()) {
                inv.bibliography_anchors.insert(id.into(), number);
            }
        }
        if !line.trim().is_empty(){
            if syntax::standalone_image(&line){let p=prior.last().map(|p|p.0).unwrap_or(0);images.insert(number,*images.get(&p).unwrap_or(&number));}
            if validate::entry(&line).is_some()&&anchor.is_some_and(|a|rx!(r"(?i)^(?:s?ref)(?:-[A-Za-z][A-Za-z0-9]*)*-?[1-9][0-9]{0,8}$").is_match(a)){
                inv.event("reference",number,number);inv.event("bibliography",number,number);
            }
            if rx!(r"^(?:- |[0-9]+\. )").is_match(&line){inv.event("list",number,number);}
            if line.starts_with("> "){inv.event("metadata",number,number);}
            if line.starts_with("> 译注："){inv.event("translator_note",number,number);}
            if rx!(r"^ {0,3}##[ \t]+\[(?:Zotero ?原条目|Zotero Item)\]\(zotero://select/[^\s)]+\)[ \t]*$").is_match(&line){inv.event("zotero_link",number,number);}
            inv.event("paragraph",number,number);
            if prior.len()==2{prior.remove(0);}prior.push((number,line.clone()));
        }
        inv.scan_links(heading_line,number);
        if validate::heading(heading_line).is_none(){
            let links=syntax::scan_links(&line);
            let wiki=rx!(r"!?\[\[[^\]\r\n]*\]\]").find_iter(&line).map(|m|m.range()).collect::<Vec<_>>();
            let mentions=rx!(r"(?i)\b(?:sections?|sects?\.|secs?\.|appendix|appendices)\s+(?:[A-Z]?\d+(?:\.\d+)*|[A-Z]\b)|第\s*[0-9一二三四五六七八九十]+(?:\.\d+)*\s*[章节]|附录\s*[A-Z0-9]+");
            for m in mentions.find_iter(&line).filter(|m|!links.iter().any(|l|l.start<=m.start()&&m.end()<=l.end)&&
                !wiki.iter().any(|s|s.start<=m.start()&&m.end()<=s.end)){
                inv.section_mentions.push((number,m.as_str().to_owned()));
            }
        }
    }
    inv.counts.insert("images".into(),inv.resources.len());Ok(inv)
}


#[cfg(test)]
mod math_environment_tests {
    #[test]
    fn links_after_multibyte_inline_spans_keep_their_targets() {
        let text = "见 `中文 [[#隐藏]]` 和 $× [[#隐去]]$ 后的 [[#2 $L^2$ 方法|第2节]]、[[#^sec-2]]、[第3节](<#3 结果>)、![图](<media/a.png>)、![[media/图.png]]";
        let inventory = super::inspect(text).unwrap();
        assert_eq!(inventory.targets, vec![
            ("heading", "2 $L^2$ 方法".into(), 1),
            ("block", "sec-2".into(), 1),
            ("heading", "3 结果".into(), 1),
        ]);
        assert_eq!(inventory.resources, vec![
            ("media/a.png".into(), 1, "markdown"),
            ("media/图.png".into(), 1, "wiki"),
        ]);
    }

    #[test]
    fn attached_delimiters_preserve_alignment_and_following_image(){
        let text=r"$$\begin{aligned}
a &= b \\
c &= d
\end{aligned}$$

![[文献/attachments/fig1.png]]";
        let inventory=super::inspect(text).unwrap();
        assert_eq!(inventory.counts["equations"],1);
        assert_eq!(inventory.resources.len(),1);
        assert!(!crate::validate::validate_note(text).iter().any(|f|f.code.starts_with("MATH_")));
        assert!(crate::validate::validate_note(&text.replace(r"\\",r"\")).iter()
            .any(|f|f.code=="MATH_ALIGNMENT_ROW_END" && f.line==2));
    }
}
