//! Real vault discovery and conservative reference identity candidates.
//! A note footer is a locator, not proof of its publication version.
use anyhow::{ensure,Context,Result};
use serde_json::{json,Value};
use std::{borrow::Cow,collections::{BTreeMap,BTreeSet},fs,path::{Path,PathBuf}};
use crate::{check_ledger,files,path,path_text,properties,syntax};
const LIMIT:u64=32*1024*1024;
const MAX_NOTES:usize=250_000;
const BOUNDARY:&str="Read-only vault note and Zotero-record identity candidates. Exact bibliographic metadata and the original-item URI are evidence, not proof of the note's full text or publication version. No note is created, rewritten, linked automatically, or deleted.";
fn text(v:&Value)->Option<&str>{v.as_str().filter(|s|!s.trim().is_empty())}
fn norm(s:&str)->String{
    use unicode_normalization::UnicodeNormalization;
    use unicode_casefold::UnicodeCaseFold;
    s.nfc().collect::<String>().case_fold().collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}
fn portable(raw:&str)->Result<PathBuf>{
    ensure!(!raw.is_empty()&&!raw.contains(['\\',':','\0'])&&!raw.split('/').any(|s|s.is_empty()||matches!(s,"."|"..")),"Use explicit vault-relative POSIX path");
    let p=PathBuf::from(raw);ensure!(p.is_relative(),"Absolute vault path prohibited");Ok(p)
}
fn rel(root:&Path,p:&Path)->Result<String>{
    let r=p.strip_prefix(root)?;
    let rows=r.components().map(|c|match c{std::path::Component::Normal(v)=>v.to_str().context("Non-Unicode vault path"),_=>Err(anyhow::anyhow!("Invalid vault path"))}).collect::<Result<Vec<_>>>()?;
    Ok(rows.join("/"))
}
fn contained(root:&Path,p:&Path)->Result<PathBuf>{
    let p=files::canonical(p)?;ensure!(p.starts_with(root),"Resolved path escapes confirmed vault");Ok(p)
}
fn no_link(p:&Path)->Result<()>{
    let m=fs::symlink_metadata(p)?;
    ensure!(!files::is_linked(p,&m),"Linked vault entry requires explicit review");
    Ok(())
}
pub(crate) fn parse_uri(s:&str)->Option<(Option<u64>,String)>{
    let s=s.strip_prefix("zotero://select/")?;
    let (group,k)=if let Some(k)=s.strip_prefix("library/items/"){(None,k)}
        else{let s=s.strip_prefix("groups/")?;let (group,k)=s.split_once("/items/")?;(Some(group.parse::<u64>().ok().filter(|n|*n>0)?),k)};
    if k.len()!=8||!k.bytes().all(|b|b.is_ascii_uppercase()||b.is_ascii_digit()){return None;}
    Some((group,k.to_owned()))
}
fn fence(s:&str)->Option<(u8,usize,&str)>{
    let body=s.trim_start_matches(' ');if s.len()-body.len()>3{return None;}
    let first=*body.as_bytes().first()?;
    if first!=b'~'&&first!=96{return None;}
    let n=body.as_bytes().iter().take_while(|v|**v==first).count();
    (n>=3).then(||(first,n,body[n..].trim()))
}
fn blank_bytes(data:&mut[u8],a:usize,b:usize){
    for c in &mut data[a..b]{if !matches!(*c,b'\r'|b'\n'){*c=b' ';}}
}
fn mask_line_comments<'a>(line:&'a str,state:&mut Option<&'static str>)->Cow<'a,str>{
    if state.is_none()&&!line.contains("<!--")&&!line.contains("%%"){return Cow::Borrowed(line);}
    let mut buf=line.as_bytes().to_vec();
    let mut i=0usize;
    let b=line.len();
    while i<b{
        if let Some(end)=*state{
            if let Some(n)=line[i..b].find(end){let n=i+n+end.len();blank_bytes(&mut buf,i,n);i=n;*state=None;}
            else{blank_bytes(&mut buf,i,b);break;}
        }else{
            let x=line[i..b].find("<!--").map(|n|(i+n,4,"-->"));
            let y=line[i..b].find("%%").map(|n|(i+n,2,"%%"));
            let Some((at,n,end))=(match(x,y){(Some(a),Some(b))=>Some(if a.0<b.0{a}else{b}),(a,b)=>a.or(b)})else{break;};
            if syntax::escaped(line,at){i=at+n;continue;}
            blank_bytes(&mut buf,at,at+n);i=at+n;*state=Some(end);
        }
    }
    Cow::Owned(String::from_utf8(buf).expect("equal-byte mask"))
}
fn collect_delimiter_spans(prose_lines:&[(usize,Cow<'_,str>)],mark:u8,masked:&[(usize,usize)])->Vec<(usize,usize)>{
    let mut ranges=Vec::new();
    let mut open:Option<(usize,usize)>=None;
    let mut mask_idx=0usize;
    for (line_start,line) in prose_lines{
        let bytes=line.as_bytes();
        if !bytes.contains(&mark){continue;}
        let mut i=0usize;
        while i<bytes.len(){
            let g=line_start+i;
            while mask_idx<masked.len()&&masked[mask_idx].1<=g{mask_idx+=1;}
            if mask_idx<masked.len()&&masked[mask_idx].0<=g{
                let end_in_line=(masked[mask_idx].1-line_start).min(bytes.len());
                i=end_in_line.max(i+1);
                continue;
            }
            if bytes[i]!=mark||syntax::escaped(line,i){i+=1;continue;}
            let a=i;
            while i<bytes.len()&&bytes[i]==mark{
                let gi=line_start+i;
                while mask_idx<masked.len()&&masked[mask_idx].1<=gi{mask_idx+=1;}
                if mask_idx<masked.len()&&masked[mask_idx].0<=gi{break;}
                i+=1;
            }
            let n=i-a;
            if let Some((b,m))=open{
                if n==m{ranges.push((b,line_start+i));open=None;}
            }else{
                open=Some((line_start+a,n));
            }
        }
    }
    ranges
}
fn in_delimited_span(prose_lines:&[(usize,Cow<'_,str>)],target_byte:usize,mark:u8)->bool{
    let masked=if mark==b'$'{collect_delimiter_spans(prose_lines,96,&[])}else{vec![]};
    let spans=collect_delimiter_spans(prose_lines,mark,&masked);
    spans.partition_point(|&(a,_)|a<=target_byte).checked_sub(1).is_some_and(|idx|target_byte<spans[idx].1)
}
fn any_delimited(prose_lines:&[(usize,Cow<'_,str>)],targets:&[usize])->Vec<bool>{
    let backticks=collect_delimiter_spans(prose_lines,96,&[]);
    let dollars=collect_delimiter_spans(prose_lines,b'$',&backticks);
    targets.iter().map(|&pos|{
        let in_bt=backticks.partition_point(|&(a,_)|a<=pos).checked_sub(1).is_some_and(|idx|pos<backticks[idx].1);
        let in_dl=dollars.partition_point(|&(a,_)|a<=pos).checked_sub(1).is_some_and(|idx|pos<dollars[idx].1);
        in_bt||in_dl
    }).collect()
}
fn find_zotero_footers(bytes:&[u8])->Result<Vec<Value>>{
    let text=std::str::from_utf8(bytes)?;
    let raw=text.strip_prefix('\u{feff}').unwrap_or(text);
    let rows=syntax::lines(raw);
    let trimmed_end=raw.trim_end().len();
    let mut front=rows.first().is_some_and(|r|syntax::body(raw,*r).trim()=="---");
    let mut opened:Option<(u8,usize)>=None;
    let mut comment:Option<&'static str>=None;
    let mut prose_lines:Vec<(usize,Cow<'_,str>)>=Vec::with_capacity(rows.len());
    let mut prior_headings:Vec<(usize,Value)>=Vec::new();
    let mut final_locator:Option<(usize,Value)>=None;
    for(i,&r)in rows.iter().enumerate(){
        let body=syntax::body(raw,r);
        if front{
            if i>0&&body.trim()=="---"{front=false;}
            continue;
        }
        if let Some((mark,count))=opened{
            if fence(body).is_some_and(|(m,n,x)|m==mark&&n>=count&&x.is_empty()){opened=None;}
            continue;
        }
        let safe=mask_line_comments(body,&mut comment);
        if let Some((mark,n,_))=fence(&safe){opened=Some((mark,n));continue;}
        let indent=safe.chars().take_while(|c|matches!(c,' '|'\t')).fold(0usize,|n,c|if c=='\t'{n+4-n%4}else{n+1});
        if indent>=4{continue;}
        let has_candidate=safe.contains("](")&&safe.contains("select");
        prose_lines.push((r.start,safe));
        if !has_candidate{continue;}
        let safe_ref=prose_lines.last().unwrap().1.as_ref();
        for l in syntax::scan_links(safe_ref){
            if l.image{continue;}
            let span_start=r.start+l.start;
            let span_end=r.start+l.end;
            let label=&raw[r.start+l.label_start..r.start+l.label_end];
            if !matches!(norm(label).as_str(),"zotero 原条目"|"zotero原条目"|"zotero item"){continue;}
            let Some((group,k))=parse_uri(&l.href)else{continue;};
            let prefix=&raw[r.start..span_start];
            let heading=prefix.strip_prefix("##").is_some_and(|rest|!rest.is_empty()&&rest.bytes().all(|b|matches!(b,b' '|b'\t')));
            if !heading{
                if !prefix.is_empty(){continue;}
                let previous=&raw[..r.start];
                let previous=previous.strip_suffix("\r\n").or_else(||previous.strip_suffix(['\r','\n'])).unwrap_or(previous);
                if !previous.rsplit(['\r','\n']).next().unwrap_or_default().trim().is_empty(){continue;}
            }
            let same_line=&raw[span_end..r.body_end];
            if !same_line.bytes().all(|b|matches!(b,b' '|b'\t')){continue;}
            if span_end==trimmed_end||heading{
                let snippet=&raw[span_start..span_end];
                let start_cp=raw[..span_start].chars().count();
                let end_cp=start_cp+snippet.chars().count();
                let locator=json!({"group_id":group,"item_key":k,"uri":l.href,"locator":{"kind":"characters","unit":"unicode_code_points","start":start_cp,"end":end_cp,"sha256":files::digest(snippet.as_bytes())}});
                if span_end==trimmed_end{final_locator=Some((span_start,locator));}
                else{prior_headings.push((span_start,locator));}
            }
        }
    }
    ensure!(!front&&opened.is_none()&&comment.is_none(),"MAP_UNCLOSED_MARKUP: finish frontmatter/fences/comments");
    let Some((final_start,locator))=final_locator else{return Ok(vec![]);};
    if prior_headings.is_empty(){
        if in_delimited_span(&prose_lines,final_start,96)||in_delimited_span(&prose_lines,final_start,b'$'){return Ok(vec![]);}
        return Ok(vec![locator]);
    }
    let mut positions:Vec<usize>=prior_headings.iter().map(|(pos,_)|*pos).collect();
    positions.push(final_start);
    let hidden=any_delimited(&prose_lines,&positions);
    if *hidden.last().unwrap(){return Ok(vec![]);}
    let mut out:Vec<Value>=prior_headings.into_iter().zip(hidden).filter_map(|((_,loc),is_hidden)|(!is_hidden).then_some(loc)).collect();
    out.push(locator);
    Ok(out)
}
fn inspect_note(p:&Path,root:&Path)->Result<Value>{
    no_link(p)?;ensure!(fs::metadata(p)?.len()<=LIMIT,"Note exceeds size budget");
    let (raw,b)=files::read_bound(p)?;ensure!(raw.len() as u64<=LIMIT,"Note exceeds size budget");
    let parts=properties::split(&raw)?;
    let meta=if let Some(payload)=parts.payload{properties::parse_yaml(payload)?}else{Value::Null};
    // The source link must itself be the final visible standalone footer
    // line. A matching link at the end of a sentence, a list/blockquote, or
    // a table field is not a footer; unrelated historical HTML tags or prose
    // inequalities in the body must not block library indexing.
    let locations=find_zotero_footers(&raw)?;
    ensure!(check_ledger::bind_file(p)?==b,"Note changed during inspection");
    Ok(json!({"relative_path":rel(root,p)?,"file":b,"metadata":meta,"identity_candidates":locations,
        "status":if locations.len()==1{"item_locator_found"}else if locations.is_empty(){"item_locator_missing"}else{"ambiguous_item_locator"},
        "publication_version":"not_assessed"}))
}
fn scan(root:&Path,literature:&Path,excluded:&[PathBuf],mut progress:impl FnMut(usize,usize,&str))->Result<(Vec<Value>,Vec<Value>)>{
    let mut stack=vec![literature.to_owned()];let mut paths=vec![];let mut issues=vec![];let mut count=0usize;
    while let Some(dir)=stack.pop(){
        for entry in fs::read_dir(&dir)?{
            let entry=entry?;let p=entry.path();count+=1;ensure!(count<=MAX_NOTES*10,"Vault traversal exceeds budget");
            if excluded.iter().any(|e|p.starts_with(e)){continue;}
            let name=entry.file_name().to_string_lossy().to_ascii_lowercase();
            if matches!(name.as_str(),".obsidian"|".trash"|".z2o-backups"|".git"|"template"|"templates"|"attachments"|"backups"|"drafts"){continue;}
            let ty=entry.file_type()?;
            if no_link(&p).is_err(){issues.push(json!({"path":path_text(&p)?,"reason":"linked_entry_not_scanned"}));continue;}
            if ty.is_dir(){stack.push(p);continue;}
            if ty.is_file()&&p.extension().and_then(|s|s.to_str()).is_some_and(|s|s.eq_ignore_ascii_case("md")){
                paths.push(p);ensure!(paths.len()<=MAX_NOTES,"Vault note count exceeds budget");
            }
        }
    }
    paths.sort();let n=paths.len();let mut rows=Vec::with_capacity(n);
    for(i,p)in paths.into_iter().enumerate(){
        match inspect_note(&p,root){
            Ok(v)=>rows.push(v),
            Err(e)=>issues.push(json!({"path":path_text(&p)?,"reason":format!("{e:#}")}))
        }
        if (i+1)%64==0||i+1==n{progress(i+1,n,"index actual library note identities");}
    }
    Ok((rows,issues))
}
pub fn directory_fingerprint(root:&Path,literature:&Path,excluded:&[PathBuf],personal_library_id:Option<u64>)->Result<Value>{
    let mut stack=vec![literature.to_owned()];
    let mut entries=Vec::new();
    let mut count=0usize;
    while let Some(dir)=stack.pop(){
        for entry in fs::read_dir(&dir)?{
            let entry=entry?;
            let p=entry.path();
            count+=1;
            ensure!(count<=MAX_NOTES*10,"Vault traversal exceeds budget");
            if excluded.iter().any(|e|p.starts_with(e)){continue;}
            let name=entry.file_name().to_string_lossy().to_ascii_lowercase();
            if matches!(name.as_str(),".obsidian"|".trash"|".z2o-backups"|".git"|"template"|"templates"|".attachments"|"attachments"|"backups"|"drafts"){continue;}
            let ty=entry.file_type()?;
            if no_link(&p).is_err(){continue;}
            if ty.is_dir(){stack.push(p);continue;}
            if ty.is_file()&&p.extension().and_then(|s|s.to_str()).is_some_and(|s|s.eq_ignore_ascii_case("md")){
                let meta=entry.metadata()?;
                let mtime_ns=meta.modified().ok().and_then(|t|t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0u128,|d|d.as_nanos());
                entries.push(json!([rel(root,&p)?,meta.len(),mtime_ns.to_string()]));
            }
        }
    }
    entries.sort_by(|a,b|a[0].as_str().cmp(&b[0].as_str()));
    let excl_text:Vec<String>=excluded.iter().filter_map(|p|path_text(p).ok()).collect();
    let payload=serde_json::to_vec(&json!({
        "vault_root":path_text(root)?,
        "literature_root":path_text(literature)?,
        "excluded_roots":excl_text,
        "personal_library_id":personal_library_id,
        "entries":entries,
    }))?;
    Ok(json!({"fingerprint":files::digest(&payload),"file_count":entries.len()}))
}
pub fn index(vault:&Path,literature_relative:&str,excluded_relative:&Value,personal_library_id:Option<u64>,mut progress:impl FnMut(usize,usize,&str))->Result<Value>{
    ensure!(personal_library_id.is_none_or(|id|id>0),"Confirmed personal library ID must not be the route alias zero");
    let root=files::canonical(vault)?;
    ensure!(root.is_dir()&&root.join(".obsidian").is_dir(),"Confirm an actual Obsidian vault root");
    let literature=contained(&root,&root.join(portable(literature_relative)?))?;
    ensure!(literature.is_dir(),"Literature directory required");
    let mut excluded=Vec::new();
    for raw in excluded_relative.as_array().context("Explicit excluded relative roots required")?{
        let p=root.join(portable(raw.as_str().context("Excluded relative root")?)?);
        let p=if p.exists(){contained(&root,&p)?}else{p};
        ensure!(p!=root&&p!=literature&&!literature.starts_with(&p),"Do not exclude whole literature root");
        excluded.push(p);
    }
    excluded.sort();excluded.dedup();
    let fp=directory_fingerprint(&root,&literature,&excluded,personal_library_id)?;
    let (notes,issues)=scan(&root,&literature,&excluded,&mut progress)?;
    Ok(json!({"schema_version":1,"vault_root":path_text(&root)?,"literature_root":path_text(&literature)?,
        "excluded_roots":excluded,"confirmed_personal_library_id":personal_library_id,
        "directory_fingerprint":fp["fingerprint"],"indexed_file_count":fp["file_count"],
        "notes":notes,"issues":issues,"scan_complete":issues.is_empty(),
        "source_fidelity":"not_assessed","boundary":BOUNDARY}))
}
pub fn index_cached(vault:&Path,literature_relative:&str,excluded_relative:&Value,personal_library_id:Option<u64>,cache_output:&Path,mut progress:impl FnMut(usize,usize,&str))->Result<Value>{
    ensure!(personal_library_id.is_none_or(|id|id>0),"Confirmed personal library ID must not be the route alias zero");
    let root=files::canonical(vault)?;
    ensure!(root.is_dir()&&root.join(".obsidian").is_dir(),"Confirm an actual Obsidian vault root");
    let literature=contained(&root,&root.join(portable(literature_relative)?))?;
    ensure!(literature.is_dir(),"Literature directory required");
    let mut excluded=Vec::new();
    for raw in excluded_relative.as_array().context("Explicit excluded relative roots required")?{
        let p=root.join(portable(raw.as_str().context("Excluded relative root")?)?);
        let p=if p.exists(){contained(&root,&p)?}else{p};
        ensure!(p!=root&&p!=literature&&!literature.starts_with(&p),"Do not exclude whole literature root");
        excluded.push(p);
    }
    excluded.sort();excluded.dedup();
    let fp=directory_fingerprint(&root,&literature,&excluded,personal_library_id)?;
    if cache_output.is_file(){
        if let Ok((raw,b))=files::read_bound(cache_output){
            if let Ok(s)=std::str::from_utf8(&raw){
                if let Ok(mut cached)=crate::parse_json(s){
                    if cached["schema_version"].as_u64()==Some(1)&&cached["directory_fingerprint"]==fp["fingerprint"]{
                        cached["cache_hit"]=json!(true);
                        cached["saved_record"]=b;
                        return Ok(cached);
                    }
                }
            }
        }
    }
    let mut fresh=index(vault,literature_relative,excluded_relative,personal_library_id,&mut progress)?;
    fresh["cache_hit"]=json!(false);
    Ok(fresh)
}
fn doi(s:&str)->String{
    let s=s.trim().to_ascii_lowercase();
    s.strip_prefix("https://doi.org/").or_else(||s.strip_prefix("http://doi.org/")).or_else(||s.strip_prefix("doi:")).unwrap_or(&s).trim().to_owned()
}
fn author_tokens(v:&Value)->Option<Vec<String>>{
    let rows=v.as_array()?;let mut result=vec![];
    for r in rows{
        let role=r["creatorType"].as_str()?;
        if !matches!(role,"author"|"inventor"){continue;}
        let name=if let Some(s)=text(&r["name"]){norm(s)}else{
            let last=text(&r["lastName"])?;let first=r["firstName"].as_str().unwrap_or("");
            norm(&format!("{first} {last}"))
        };
        if name.is_empty(){return None;}result.push(name);
    }
    (!result.is_empty()).then_some(result)
}
fn year(s:&str)->Option<String>{
    static RE:std::sync::OnceLock<regex::Regex>=std::sync::OnceLock::new();
    let r=RE.get_or_init(||regex::Regex::new(r"(?:^|[^0-9])([12][0-9]{3})(?:[^0-9]|$)").expect("static year regex"));
    let v=r.captures(s)?;Some(v[1].to_owned())
}
fn identity(v:&Value)->Option<(&str,u64,&str)>{
    let kind=v["library"]["type"].as_str()?;let id=v["library"]["id"].as_u64()?;let key=v["key"].as_str()?;
    (matches!(kind,"user"|"group")&&id>0&&key.len()==8&&v["data"]["key"]==key).then_some((kind,id,key))
}
fn first_author_surname(data: &Value) -> Option<String> {
    let author = data["creators"].as_array()?.iter().find(|row| row["creatorType"] == "author")?;
    text(&author["lastName"]).map(norm).or_else(|| text(&author["name"]).and_then(surname_hint))
}

fn surname_hint(name: &str) -> Option<String> {
    let surname = if let Some((surname, _)) = name.split_once(',') {
        surname.trim()
    } else {
        name.split_whitespace().last()?
    };
    (!surname.is_empty()).then(|| norm(surname))
}

fn citation_arxiv(data: &Value) -> Option<String> {
    for field in ["arxiv", "arxiv_id", "archiveID", "DOI", "doi", "url", "extra", "libraryCatalog"] {
        let Some(raw) = text(&data[field]) else { continue };
        let input = if matches!(field, "arxiv" | "arxiv_id" | "archiveID") {
            json!({"archiveID":raw})
        } else {
            json!({(field):raw})
        };
        if let Some(id) = crate::tex_source::detect_arxiv_id(&input, None) {
            return Some(id.to_ascii_lowercase());
        }
    }
    None
}

fn arxiv_work(id: &str) -> &str {
    id.rsplit_once('v').filter(|(_, version)| !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit()))
        .map_or(id, |(work, _)| work)
}

fn close_title(first: &str, second: &str) -> bool {
    let (short, long) = if first.chars().count() < second.chars().count() { (first, second) } else { (second, first) };
    let short_len = short.chars().count();
    short_len >= 20 && long.contains(short) && short_len * 100 >= long.chars().count() * 96
}

fn citation_year(reference: &Value) -> Option<String> {
    if let Some(structured) = reference.get("year").filter(|value| !value.is_null()) {
        return text(structured).and_then(year)
            .or_else(|| structured.as_u64().filter(|n| (1000..=2999).contains(n)).map(|n| n.to_string()));
    }
    let source = text(&reference["source_line"]).or_else(|| text(&reference["text"]))?;
    let source = crate::validate::anchor(source).map_or(source, |id| {
        source.trim_end().strip_suffix(id).unwrap_or(source).trim_end_matches('^').trim_end()
    });
    // Only trust a complete terminal publication year. Years in titles,
    // article numbers, DOI tokens and page ranges must not supply this field.
    static TERMINAL_YEAR: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    TERMINAL_YEAR.get_or_init(|| regex::Regex::new(
        r"(?:[,，][ \t]+([12][0-9]{3})|[ \t]+\(([12][0-9]{3})\))[.。]?$"
    ).expect("static regex")).captures(source.trim_end())
        .and_then(|captures| captures.get(1).or_else(|| captures.get(2)))
        .map(|value| value.as_str().to_owned())
}

/// Match every reference against all retrieved Zotero items, including items
/// with no corresponding Vault note. Weak evidence is reported separately.
pub fn match_zotero_catalogs(catalogs: &[Value], references: &Value) -> Result<Value> {
    let references = references.as_array().context("Expected reference array")?;
    let mut by_doi = BTreeMap::<String, Vec<&Value>>::new();
    let mut by_title = BTreeMap::<String, Vec<&Value>>::new();
    let mut by_first_author = BTreeMap::<String, Vec<&Value>>::new();
    let mut by_arxiv = BTreeMap::<String, Vec<&Value>>::new();
    for catalog in catalogs {
        for row in catalog["items"].as_array().context("Expected Zotero catalog items")? {
            let data = &row["data"];
            if let Some(value) = text(&data["DOI"]).map(doi) {
                by_doi.entry(value).or_default().push(row);
            }
            if let Some(value) = text(&data["title"]).map(norm) {
                by_title.entry(value).or_default().push(row);
            }
            if let Some(name) = first_author_surname(data) {
                by_first_author.entry(name).or_default().push(row);
            }
            if let Some(value) = citation_arxiv(data) {
                by_arxiv.entry(arxiv_work(&value).to_owned()).or_default().push(row);
            }
        }
    }
    let mut decisions = Vec::with_capacity(references.len());
    let mut counts = BTreeMap::new();
    for reference in references {
        let title = text(&reference["title"]).map(norm);
        let doi_key = text(&reference["doi"]).map(doi);
        let arxiv = citation_arxiv(reference);
        let source_year = citation_year(reference);
        let source_kind = text(&reference["item_type"]);
        let source_authors = reference["authors"].as_array().and_then(|list|
            list.iter().map(|author| text(author).map(norm)).collect::<Option<Vec<_>>>()
        );
        let first_surname = text(&reference["first_author_surname"]).map(norm)
            .or_else(|| reference["authors"].as_array()?.first()?.as_str().and_then(surname_hint));
        let mut candidates = BTreeMap::new();
        let rows = doi_key.as_ref().and_then(|key| by_doi.get(key)).into_iter().flatten()
            .chain(arxiv.as_deref().and_then(|key| by_arxiv.get(arxiv_work(key))).into_iter().flatten())
            .chain(title.as_ref().and_then(|key| by_title.get(key)).into_iter().flatten())
            .chain(first_surname.as_ref().and_then(|key| by_first_author.get(key)).into_iter().flatten()
                .filter(|row| {
                    let data = &row["data"];
                    let close_year = source_year.as_deref().and_then(|s| s.parse::<i32>().ok())
                        .zip(text(&data["date"]).and_then(year).and_then(|s| s.parse::<i32>().ok()))
                        .is_some_and(|(a, b)| (a-b).abs() <= 1);
                    close_year && title.as_deref().zip(text(&data["title"]).map(norm))
                        .is_some_and(|(source, target)| close_title(source, &target))
                }));
        for row in rows {
            let (kind, library, key) = identity(row).context("Invalid Zotero record identity")?;
            ensure!(key.bytes().all(|b| b.is_ascii_alphanumeric()), "Invalid Zotero item key");
            let data = &row["data"];
            let item_doi = text(&data["DOI"]).map(doi);
            let item_arxiv = citation_arxiv(data);
            let item_title = text(&data["title"]).map(norm);
            let item_year = text(&data["date"]).and_then(year);
            let item_authors = author_tokens(&data["creators"]);
            let item_kind = text(&data["itemType"]);
            let doi_match = doi_key.is_some() && doi_key == item_doi;
            let arxiv_match = arxiv.is_some() && arxiv == item_arxiv && source_kind == Some("preprint");
            let metadata_match = doi_key.is_none() && arxiv.is_none()
                && title.is_some() && title == item_title
                && source_year.is_some() && source_year == item_year
                && source_authors.as_ref().is_some_and(|a| !a.is_empty())
                && source_authors == item_authors;
            let metadata_conflict = title.as_ref().zip(item_title.as_ref()).is_some_and(|(a, b)| a != b)
                || source_year.as_ref().zip(item_year.as_ref()).is_some_and(|(a, b)| a != b)
                || source_authors.as_ref().zip(item_authors.as_ref()).is_some_and(|(a, b)| !a.is_empty() && a != b);
            let confirmed_journal_doi = source_kind.is_none() && item_kind == Some("journalArticle")
                && doi_match && arxiv.is_none() && source_year.is_some() && source_year == item_year
                && doi_key.as_deref().is_some_and(|id| !id.starts_with("10.48550/arxiv."));
            let version_conflict = !item_kind.is_some_and(|kind| !matches!(kind, "attachment" | "note" | "annotation"))
                || (source_kind != item_kind && !confirmed_journal_doi)
                || arxiv.as_ref().zip(item_arxiv.as_ref()).is_some_and(|(a, b)| a != b)
                || (arxiv_match && item_doi.as_deref().is_some_and(|doi| !doi.starts_with("10.48550/arxiv.")));
            let strong = !version_conflict && !metadata_conflict
                && (doi_match || (doi_key.is_none() && (arxiv_match || metadata_match)));
            let uri = if kind == "group" {
                format!("zotero://select/groups/{library}/items/{key}")
            } else {
                format!("zotero://select/library/items/{key}")
            };
            candidates.insert((kind, library, key), json!({
                "uri": uri, "title": data["title"], "date": data["date"],
                "item_type": data["itemType"], "strong": strong,
                "doi_match":doi_match, "arxiv_match":arxiv_match,
                "metadata_match":metadata_match, "metadata_conflict":metadata_conflict, "version_conflict":version_conflict,
                "type_confirmed_by_journal_doi_and_year":confirmed_journal_doi
            }));
        }
        let strong = candidates.values().filter(|candidate| candidate["strong"] == true).collect::<Vec<_>>();
        let exact_doi_count = candidates.values().filter(|candidate| candidate["doi_match"] == true).count();
        let (status, uri) = match strong.as_slice() {
            [one] if exact_doi_count <= 1 => ("matched", one["uri"].clone()),
            [] if candidates.is_empty() => ("unmatched", Value::Null),
            _ => ("needs_review", Value::Null),
        };
        *counts.entry(status).or_insert(0usize) += 1;
        decisions.push(json!({"reference":reference,"status":status,"uri":uri,
            "candidates":candidates.into_values().collect::<Vec<_>>() }));
    }
    Ok(json!({
        "library_count": catalogs.len(),
        "libraries": catalogs.iter().map(|catalog| &catalog["library"]).collect::<Vec<_>>(),
        "counts":counts, "references":decisions
    }))
}

/// Apply only matched destinations to explicitly bound single-line reference
/// entries. Keep the visible citation, DOI link, and block anchor intact.
fn metadata_key(value: &Value) -> Option<(String, Vec<String>, String)> {
    let date = value.get("year").or_else(|| value.get("年份"))?;
    let year = text(date).and_then(year)
        .or_else(|| date.as_u64().filter(|n| (1000..=2999).contains(n))
            .map(|n| n.to_string()))?;
    let authors = value.get("authors").or_else(|| value.get("作者"))?.as_array()?.iter()
        .map(|author| text(author).map(norm)).collect::<Option<Vec<_>>>()?;
    if authors.is_empty() {
        return None;
    }
    Some((norm(text(value.get("title").or_else(|| value.get("题名"))?)?), authors, year))
}

fn metadata_type(value: &Value) -> Option<&str> {
    let name = ["item_type", "type", "类型"].iter().find_map(|key| text(&value[*key]))?;
    Some(match name {
        "期刊论文" => "journalArticle",
        "预印本" => "preprint",
        other => other,
    })
}

pub(crate) fn add_vault_reference_matches(
    vault: &Path, report: &mut Value, publication_role: Option<&str>,
) -> Result<()> {
    let root = files::canonical(vault)?;
    ensure!(root.join(".obsidian").is_dir(), "Confirm an actual Obsidian vault root");

    let edition_roots = if let Some(role @ ("source_note" | "translated_note")) = publication_role {
        let peer = if role == "source_note" { "translated_note" } else { "source_note" };
        Some((
            portable(&crate::user_profile::edition_root(&root, role)?)?,
            portable(&crate::user_profile::edition_root(&root, peer)?)?,
        ))
    } else {
        None
    };
    let mut paths = vec![root.clone()];
    let mut issues = Vec::new();
    let mut excluded = Vec::new();
    let mut by_uri = BTreeMap::<String, Vec<(PathBuf, Value)>>::new();
    let mut by_own_doi = BTreeMap::<String, Vec<(PathBuf, Value)>>::new();
    let mut by_metadata = BTreeMap::<_, Vec<(PathBuf, Value)>>::new();
    let mut count = 0usize;
    let mut visited = 0usize;
    while let Some(dir) = paths.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) => {
                issues.push(json!({"path":path_text(&dir)?, "reason":error.to_string()}));
                continue;
            }
        };
        for entry in entries {
            visited += 1;
            ensure!(visited <= MAX_NOTES * 10, "Vault traversal exceeds budget");
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    issues.push(json!({"path":path_text(&dir)?, "reason":error.to_string()}));
                    continue;
                }
            };
            let p = entry.path();
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if matches!(name.as_str(), ".obsidian" | ".git" | ".trash" | ".z2o-backups" | ".z2o_work") {
                excluded.push(rel(&root, &p)?);
                continue;
            }
            if let Err(error) = no_link(&p) {
                issues.push(json!({"path":rel(&root,&p)?, "reason":error.to_string()}));
                continue;
            }
            let kind = match entry.file_type() {
                Ok(kind) => kind,
                Err(error) => {
                    issues.push(json!({"path":rel(&root,&p)?, "reason":error.to_string()}));
                    continue;
                }
            };
            if kind.is_dir() {
                paths.push(p);
            } else if kind.is_file() && p.extension().and_then(|s|s.to_str()).is_some_and(|s| s.eq_ignore_ascii_case("md")) {
                count += 1;
                ensure!(count <= MAX_NOTES, "Vault note count exceeds budget");
                match inspect_note(&p, &root) {
                    Ok(note) => {
                        for identity in note["identity_candidates"].as_array().into_iter().flatten() {
                            if let Some(uri) = text(&identity["uri"]) {
                                by_uri.entry(uri.to_owned()).or_default().push((p.clone(), note["file"].clone()));
                            }
                        }
                        let mut declared = ["DOI", "doi"].into_iter()
                            .filter_map(|key| text(&note["metadata"][key]))
                            .map(doi).filter(|id| id.starts_with("10.") && id.contains('/'))
                            .collect::<BTreeSet<_>>();
                        if declared.len() == 1 {
                            by_own_doi.entry(declared.pop_first().unwrap()).or_default()
                                .push((p, note["file"].clone()));
                        } else if note["identity_candidates"].as_array().is_some_and(Vec::is_empty)
                            && ["DOI", "doi", "arxiv", "arxiv_id"].iter().all(|key| note["metadata"][*key].is_null())
                        {
                            if let Some(key) = metadata_key(&note["metadata"]) {
                                by_metadata.entry(key).or_default().push((p, note["file"].clone()));
                            }
                        }
                    }
                    Err(error) => issues.push(json!({"path":rel(&root,&p)?, "reason":error.to_string()})),
                }
            }
        }
    }

    let complete = issues.is_empty();
    let decisions = report["references"].as_array_mut().context("Expected reference decisions")?;
    for decision in decisions {
        let candidates = decision["candidates"].as_array().context("Expected match candidates")?;
        let mut matches = BTreeMap::new();
        for candidate in candidates {
            if let Some(notes) = text(&candidate["uri"]).and_then(|uri| by_uri.get(uri)) {
                for (path, binding) in notes {
                    matches.insert(rel(&root, path)?, (path, binding));
                }
            }
        }
        let own_doi = text(&decision["reference"]["doi"]).map(doi);
        if let Some(notes) = own_doi.as_ref().and_then(|id| by_own_doi.get(id)) {
            for (path, binding) in notes {
                matches.insert(rel(&root, path)?, (path, binding));
            }
        }
        let metadata = if own_doi.is_none() && citation_arxiv(&decision["reference"]).is_none() {
            metadata_key(&decision["reference"])
        } else {
            None
        };
        if let Some(notes) = metadata.as_ref().and_then(|key| by_metadata.get(key)) {
            for (path, binding) in notes {
                matches.insert(rel(&root, path)?, (path, binding));
            }
        }
        let matched_notes = matches.keys().cloned().collect::<Vec<_>>();
        let mut status = if complete { "no_identified_note" } else { "incomplete" };
        if !matches.is_empty() {
            status = "needs_review";
            let mut selected = (matches.len() == 1).then(|| matches.first_key_value()).flatten();
            if let (Some((preferred, peer)), Some(uri)) = (&edition_roots, text(&decision["uri"])) {
                if complete && matches.len() == 2 {
                    let mut preferred_note = None;
                    let mut peer_count = 0;
                    for row @ (relative, (path, binding)) in &matches {
                        let current = inspect_note(path, &root)?;
                        if &current["file"] != *binding
                            || !current["identity_candidates"].as_array().is_some_and(|ids| {
                                ids.len() == 1 && ids[0]["uri"] == uri
                            })
                        {
                            continue;
                        }
                        if current["metadata"].get("doi").or_else(|| current["metadata"].get("DOI"))
                            .and_then(text).map(doi).zip(own_doi.as_ref())
                            .is_some_and(|(target, expected)| &target != expected)
                        {
                            continue;
                        }
                        let relative = portable(relative)?;
                        if relative.starts_with(preferred) {
                            preferred_note = Some(row);
                        } else if relative.starts_with(peer) {
                            peer_count += 1;
                        }
                    }
                    if peer_count == 1 {
                        selected = preferred_note;
                    }
                }
            }
            if let Some((relative, (path, binding))) = selected.filter(|_| complete && decision["status"] != "needs_review") {
                let current = inspect_note(path, &root)?;
                let declared_dois = ["DOI", "doi"].into_iter()
                    .filter_map(|key| text(&current["metadata"][key])).map(doi).collect::<BTreeSet<_>>();
                let ids = current["identity_candidates"].as_array().context("Expected note identities")?;
                let strong_uri = text(&decision["uri"]).zip(ids.first().and_then(|id| text(&id["uri"])))
                    .is_some_and(|(source, target)| ids.len() == 1 && source == target);
                let strong_doi = own_doi.as_ref().is_some_and(|expected| {
                    declared_dois.len() == 1 && declared_dois.contains(expected)
                        && (ids.is_empty() || strong_uri)
                });
                let doi_conflict = own_doi.as_ref().is_some_and(|expected| {
                    !declared_dois.is_empty() && (declared_dois.len() != 1 || !declared_dois.contains(expected))
                });
                let strong_metadata = metadata.as_ref().is_some_and(|key| {
                    ids.is_empty() && declared_dois.is_empty()
                        && metadata_key(&current["metadata"]).as_ref() == Some(key)
                        && metadata_type(&decision["reference"]).is_none_or(|expected| {
                            metadata_type(&current["metadata"]) == Some(expected)
                        })
                });
                if &current["file"] == *binding && !doi_conflict
                    && (strong_uri || strong_doi || strong_metadata)
                {
                    decision["vault_relative"] = json!(relative);
                    status = "matched";
                }
            }
        }
        decision["vault_status"] = json!(status);
        decision["vault_candidates"] = json!(matched_notes);
    }
    excluded.sort();
    report["vault_scan"] = json!({"root":path_text(&root)?, "markdown_count":count,
        "scan_complete":complete,"excluded":excluded, "issues":issues,
        "identity_basis":["standalone_zotero_footer","frontmatter_doi","exact_frontmatter_metadata"]});
    Ok(())
}

pub(crate) fn references_from_markdown(markdown: &str) -> Result<Value> {
    let inventory = crate::inventory::inspect(markdown)?;
    ensure!(inventory.counts["bibliography"] == inventory.bibliography_anchors.len(),
        "Every bibliography entry needs a unique recognized anchor");
    let lines: Vec<_> = markdown.lines().collect();
    let mut entries: Vec<_> = inventory.bibliography_anchors.into_iter().collect();
    entries.sort_by_key(|(_, line)| *line);
    let mut rows = Vec::with_capacity(entries.len());
    for (anchor, number) in entries {
        let line = lines.get(number - 1).context("Invalid bibliography line binding")?;
        ensure!(crate::validate::anchor(line) == Some(anchor.as_str()), "Invalid bibliography anchor binding");
        let identifiers: BTreeSet<_> = syntax::scan_links(line).into_iter()
            .filter(|link| !link.image)
            .filter_map(|link| link.href.starts_with("https://doi.org/").then(|| doi(&link.href)))
            .filter(|id| id.starts_with("10.") && id.contains('/'))
            .collect();
        let identifier = (identifiers.len() == 1).then(|| identifiers.first()).flatten();
        rows.push(json!({"anchor": anchor, "source_line": line, "doi": identifier}));
    }
    Ok(json!(rows))
}

fn bibliography_vault_link(source: &str, anchor: &str, relative: &str) -> Result<String> {
    let (_, start) = crate::validate::entry(source).context("Numbered bibliography entry required")?;
    let end = source.trim_end_matches([' ', '\t']).len() - anchor.len() - 1;
    let citation = source.get(start..end).context("Empty bibliography citation")?.trim_end();
    let target = relative.strip_suffix(".md").unwrap_or(relative);
    let legacy = format!(" [[{relative}|Obsidian]]");
    let citation = citation.replacen(&legacy, "", 1);
    let encoded = relative.split('/').map(|part| {
        percent_encoding::utf8_percent_encode(part, percent_encoding::NON_ALPHANUMERIC).to_string()
    }).collect::<Vec<_>>().join("/");
    let links = syntax::scan_links(&citation);
    if citation.starts_with(&format!("[[{target}|"))
        || links.first().is_some_and(|link| !link.image && link.start == 0 && link.href == encoded)
    {
        return Ok(source.to_owned());
    }
    let mut label = String::new();
    let mut extras = Vec::new();
    let mut cursor = 0;
    for link in links {
        ensure!(!link.image, "An embedded image cannot be used as citation link text");
        label.push_str(&citation[cursor..link.start]);
        let visible = &citation[link.label_start..link.label_end];
        let original = &citation[link.start..link.end];
        if parse_uri(&link.href).is_some() {
            extras.push(original.to_owned());
        } else {
            label.push_str(visible);
            extras.push(if link.href.starts_with("https://doi.org/") {
                format!("[DOI]{}", &citation[link.label_end + 1..link.end])
            } else { original.to_owned() });
        }
        cursor = link.end;
    }
    label.push_str(&citation[cursor..]);
    let label = label.trim_end();
    ensure!(!label.trim().is_empty(), "Empty bibliography link text");
    let mut linked = source[..start].to_owned();
    if label.contains(['[', ']', '|', '\\', '<', '>']) || label.contains("%%") {
        let mut escaped = String::new();
        for ch in label.chars() {
            if ch.is_ascii_punctuation() { escaped.push('\\'); }
            escaped.push(ch);
        }
        linked.push_str(&format!("[{escaped}]({encoded})"));
    } else {
        linked.push_str(&format!("[[{target}|{label}]]"));
    }
    for extra in extras {
        linked.push(' ');
        linked.push_str(&extra);
    }
    linked.push_str(&source[source[..end].trim_end().len()..]);
    Ok(linked)
}

fn remove_reference_short_labels(line: &str) -> String {
    let mut text = line.to_owned();
    for link in syntax::scan_links(line).into_iter().rev() {
        if link.image {
            continue;
        }
        let label = &line[link.label_start..link.label_end];
        if label == "DOI" && link.href.starts_with("https://doi.org/") {
            text.replace_range(link.label_start..link.label_end, &link.href);
        } else if label == "Zotero" && parse_uri(&link.href).is_some() {
            let start = line[..link.start].trim_end_matches([' ', '\t']).len();
            text.replace_range(start..link.end, "");
        }
    }
    text
}

/// Apply matched destinations to explicitly bound single-line reference entries.
pub fn link_zotero_references(markdown: &str, report: &Value) -> Result<String> {
    let inventory = crate::inventory::inspect(markdown)?;
    ensure!(inventory.counts.get("bibliography").copied().unwrap_or_default() == inventory.bibliography_anchors.len(),
        "Every bibliography entry needs a unique recognized anchor");
    let lines: Vec<_> = markdown.split_inclusive('\n').collect();
    let mut entries = BTreeMap::new();
    for decision in report["references"].as_array().context("Expected Zotero match decisions")? {
        let reference = &decision["reference"];
        let reference_anchor = |field: &str| -> Result<Option<&str>> {
            match reference.get(field) {
                None | Some(Value::Null) => Ok(None),
                Some(value) => {
                    let value = value.as_str().context("Reference anchor must be a string")?;
                    Ok(Some(value.strip_prefix('^').unwrap_or(value)))
                }
            }
        };
        let primary = reference_anchor("anchor")?;
        let alias = reference_anchor("source_anchor")?;
        ensure!(primary.zip(alias).is_none_or(|(a, b)| a == b), "Conflicting reference anchors");
        let anchor = primary.or(alias).context("Reference anchor required for link insertion")?;
        ensure!(crate::validate::citation_preview_anchor(anchor).is_some(), "Invalid reference anchor");
        let number = *inventory.bibliography_anchors.get(anchor).context("Reference anchor is outside the bibliography")?;
        let line = lines[number - 1].trim_end_matches(['\r', '\n']);
        let source = reference["source_line"].as_str().context("Exact source_line required for link insertion")?;
        ensure!(!source.contains(['\r', '\n']) && crate::validate::anchor(source) == Some(anchor),
            "Invalid source entry binding");
        let replacement = match decision["uri"].as_str() {
            Some(uri) => {
                ensure!(parse_uri(uri).is_some(), "Invalid Zotero match URI");
                let zotero_links: Vec<_> = syntax::scan_links(source).into_iter()
                    .filter(|link| !link.image && parse_uri(&link.href).is_some()).collect();
                if zotero_links.is_empty() {
                    let trimmed = source.trim_end_matches([' ', '\t']);
                    let anchor_start = trimmed.len() - anchor.len() - 1;
                    let prefix = trimmed[..anchor_start].trim_end_matches([' ', '\t']);
                    format!("{prefix} [Zotero]({uri}){}", &source[prefix.len()..])
                } else {
                    ensure!(zotero_links.len() == 1 && zotero_links[0].href == uri,
                        "Existing Zotero link conflicts with the matched item");
                    source.to_owned()
                }
            }
            None => source.to_owned(),
        };
        let (replacement, legacy) = if let Some(relative) = text(&decision["vault_relative"]) {
            portable(relative)?;
            ensure!(!relative.contains(['[', ']', '|', '#', '^', '\r', '\n']), "Ambiguous vault link target");
            let link = format!("[[{relative}|Obsidian]]");
            let legacy = if replacement.contains(&link) {
                replacement.clone()
            } else {
                let trimmed = replacement.trim_end_matches([' ', '\t']);
                let anchor_start = trimmed.len() - anchor.len() - 1;
                let prefix = trimmed[..anchor_start].trim_end_matches([' ', '\t']);
                format!("{prefix} {link}{}", &replacement[prefix.len()..])
            };
            (bibliography_vault_link(&replacement, anchor, relative)?, Some(legacy))
        } else {
            (replacement, None)
        };
        let previous = replacement;
        let mut replacement = remove_reference_short_labels(&previous);
        if decision["vault_relative"].is_null() {
            if let Some(uri) = decision["uri"].as_str() {
                let (_, start) = crate::validate::entry(&replacement).context("Numbered bibliography entry required")?;
                let end = replacement.trim_end_matches([' ', '\t']).len() - anchor.len() - 1;
                let citation = replacement[start..end].trim_end();
                if !citation.is_empty() && syntax::scan_links(citation).is_empty()
                    && !citation.contains(['[', ']', '<', '>']) {
                    let escaped = citation.replace('\\', "\\\\");
                    let tail = start + citation.len();
                    replacement.replace_range(start..tail, &format!("[{escaped}]({uri})"));
                }
            }
        }
        ensure!(line == source || line == replacement || line == previous || legacy.as_deref() == Some(line),
            "Source reference line no longer matches");
        ensure!(entries.insert(number, replacement).is_none(), "Duplicate reference anchor binding");
    }
    ensure!(entries.len() == inventory.bibliography_anchors.len(), "Every visible bibliography anchor must have a reference decision");
    let mut linked = String::with_capacity(markdown.len());
    for (index, line) in lines.into_iter().enumerate() {
        if let Some(replacement) = entries.get(&(index + 1)) {
            let body = line.trim_end_matches(['\r', '\n']);
            linked.push_str(replacement);
            linked.push_str(&line[body.len()..]);
        } else {
            linked.push_str(line);
        }
    }
    Ok(linked)
}

#[test]
fn reference_anchor_alias_still_requires_a_matching_source_line() {
    let line = "1. Author. Research article. ^ref-1";
    let note = format!("## References\n{line}\n");
    let mut report = json!({"references":[{"reference":{"anchor":"ref-1","source_line":line}}]});
    assert_eq!(link_zotero_references(&note, &report).unwrap(), note);
    let reference = &mut report["references"][0]["reference"];
    reference["anchor"] = Value::Null;
    reference["source_anchor"] = json!("^ref-1");
    assert_eq!(link_zotero_references(&note, &report).unwrap(), note);
    report["references"][0]["reference"]["anchor"] = json!("^ref-2");
    assert!(link_zotero_references(&note, &report).is_err());
    report["references"][0]["reference"]["anchor"] = Value::Null;
    assert!(link_zotero_references(&note.replace("Research article", "Other article"), &report).is_err());
}

/// Recheck the actual note and the actual bound raw Zotero data. Bibliographic
/// identity requires all confirmed source fields, including publication type.
/// Even unique exact candidates still require publication-version observation.
pub fn match_reference(index_path:&Path,index_sha:&str,catalog_path:&Path,catalog_sha:&str,reference:&Value)->Result<Value>{
    let bind=|p:&Path,hash:&str|->Result<(Value,Value)>{
        ensure!(fs::metadata(p)?.len()<=256*1024*1024,"Index/catalog exceeds input budget");
        let(raw,b)=files::read_bound(p)?;
        ensure!(raw.len()<=256*1024*1024&&b["sha256"]==hash,"Library evidence binding changed");
        Ok((crate::parse_json(std::str::from_utf8(&raw)?)?,b))
    };
    let (index,ib)=bind(index_path,index_sha)?;let (catalog,cb)=bind(catalog_path,catalog_sha)?;
    ensure!(index["schema_version"].as_u64()==Some(1)&&catalog["schema_version"].as_u64()==Some(1),"Unsupported library evidence schema");
    let root=files::canonical(&path(&index["vault_root"])?)?;
    let kind=catalog["library"]["type"].as_str().context("Actual catalog library kind required")?;
    let library_id=catalog["library"]["id"].as_u64().filter(|id|*id>0).context("Actual catalog library ID required")?;
    ensure!(matches!(kind,"user"|"group"),"Unsupported catalog library");
    if kind=="user"{ensure!(index["confirmed_personal_library_id"].as_u64()==Some(library_id),"Confirm the personal Zotero library associated with the vault; route alias 0 is not identity");}
    let title=norm(text(&reference["title"]).context("Actual original source title required")?);
    let date=text(&reference["year"]).context("Actual source year string required")?;
    ensure!(date.len()==4&&date.bytes().all(|b|b.is_ascii_digit()),"Original four-digit year required");
    let item_type=text(&reference["item_type"]).context("Explicit original publication type required")?;
    let authors=reference["authors"].as_array().filter(|v|!v.is_empty()&&v.iter().all(|v|text(v).is_some())).context("Original full author names required")?
        .iter().map(|v|norm(v.as_str().unwrap())).collect::<Vec<_>>();
    let expected_doi=text(&reference["doi"]).map(doi);
    let mut by_key=BTreeMap::<(Option<u64>,String),Vec<&Value>>::new();
    for r in catalog["items"].as_array().context("Actual raw Zotero catalog required")?{
        let Some((record_kind,id,k))=identity(r)else{anyhow::bail!("Invalid raw catalog object");};
        ensure!(record_kind==kind&&id==library_id,"Catalog contains another library");
        by_key.entry((if kind=="group"{Some(id)}else{None},k.to_owned())).or_default().push(r);
    }
    let mut candidates=vec![];let mut unidentified=0usize;let mut missing_catalog_record=0usize;
    for n in index["notes"].as_array().context("Actual indexed note list required")?{
        let loc=&n["identity_candidates"];
        let Some(loc)=loc.as_array().filter(|v|v.len()==1).and_then(|v|v.first())else{unidentified+=1;continue;};
        let key=(loc["group_id"].as_u64(),loc["item_key"].as_str().context("Indexed key")?.to_owned());
        if key.0!=(if kind=="group"{Some(library_id)}else{None}){continue;}
        let Some(rows)=by_key.get(&key)else{missing_catalog_record+=1;continue;};
        for r in rows{
            let data=&r["data"];
            let d=text(&data["DOI"]).map(doi);
            let same_doi=expected_doi.as_ref().is_some_and(|s|d.as_ref()==Some(s));
            let same_title=text(&data["title"]).is_some_and(|s|norm(s)==title);
            if !same_doi&&!same_title{continue;}
            let same_author=author_tokens(&data["creators"]).as_ref()==Some(&authors);
            let same_year=text(&data["date"]).and_then(year).as_deref()==Some(date);
            let same_type=data["itemType"]==item_type;
            let full=same_title&&same_author&&same_year&&same_type&&expected_doi.as_ref().is_none_or(|s|d.as_ref()==Some(s));
            let relative=n["relative_path"].as_str().context("Indexed note relative path")?;
            let p=contained(&root,&root.join(portable(relative)?))?;
            let current=inspect_note(&p,&root)?;
            ensure!(current["file"]==n["file"]&&current["identity_candidates"]==n["identity_candidates"],"Indexed note changed; refresh library index");
            candidates.push(json!({"relative_path":relative,"note":current["file"],"original_item_locator":loc,
                "raw_zotero_record":r,"same_doi":same_doi,"same_title":same_title,"same_authors":same_author,
                "same_year":same_year,"same_item_type":same_type,"all_bibliographic_fields_equal":full,
                "publication_version_review":"pending"}));
        }
    }
    let complete=index["scan_complete"]==true&&catalog["pagination_complete"]==true&&catalog["local_version_consistent"]==true&&unidentified==0&&missing_catalog_record==0;
    let status=if candidates.is_empty(){if complete{"absent_in_bound_snapshot"}else{"unavailable"}}
        else if candidates.len()!=1||candidates[0]["all_bibliographic_fields_equal"]!=true{"ambiguous"}
        else{"unique_bibliographic_candidate_requires_version_review"};
    ensure!(check_ledger::bind_file(index_path)?==ib&&check_ledger::bind_file(catalog_path)?==cb,"Library evidence changed");
    Ok(json!({"schema_version":1,"index":ib,"catalog":cb,"reference":reference,"status":status,"candidates":candidates,
        "scope_complete_at_capture":complete,"live_index_freshness":"not_assessed","unidentified_note_count":unidentified,"missing_catalog_record_count":missing_catalog_record,"match_confirmed":false,"source_fidelity":"not_assessed","boundary":BOUNDARY}))
}
pub fn match_references_batch(
    index_path:&Path,
    expected_index_sha:Option<&str>,
    catalog_path:&Path,
    expected_catalog_sha:Option<&str>,
    references:&Value,
)->Result<Value>{
    let load_bound=|p:&Path,expected:Option<&str>|->Result<(Value,Value)>{
        ensure!(fs::metadata(p)?.len()<=256*1024*1024,"Index/catalog exceeds input budget");
        let(raw,b)=files::read_bound(p)?;
        ensure!(raw.len()<=256*1024*1024,"Index/catalog exceeds input budget");
        if let Some(h)=expected{ensure!(b["sha256"]==h,"Library evidence binding changed");}
        Ok((crate::parse_json(std::str::from_utf8(&raw)?)?,b))
    };
    let (index,ib)=load_bound(index_path,expected_index_sha)?;
    let (catalog,cb)=load_bound(catalog_path,expected_catalog_sha)?;
    ensure!(index["schema_version"].as_u64()==Some(1)&&catalog["schema_version"].as_u64()==Some(1),"Unsupported library evidence schema");
    let root=files::canonical(&path(&index["vault_root"])?)?;
    let kind=catalog["library"]["type"].as_str().context("Actual catalog library kind required")?;
    let library_id=catalog["library"]["id"].as_u64().filter(|id|*id>0).context("Actual catalog library ID required")?;
    ensure!(matches!(kind,"user"|"group"),"Unsupported catalog library");
    if kind=="user"{ensure!(index["confirmed_personal_library_id"].as_u64()==Some(library_id),"Confirm the personal Zotero library associated with the vault; route alias 0 is not identity");}
    let mut by_key=BTreeMap::<(Option<u64>,String),Vec<&Value>>::new();
    for r in catalog["items"].as_array().context("Actual raw Zotero catalog required")?{
        let Some((record_kind,id,k))=identity(r)else{anyhow::bail!("Invalid raw catalog object");};
        ensure!(record_kind==kind&&id==library_id,"Catalog contains another library");
        by_key.entry((if kind=="group"{Some(id)}else{None},k.to_owned())).or_default().push(r);
    }
    let notes=index["notes"].as_array().context("Actual indexed note list required")?;
    let mut indexed=Vec::new();
    let mut unidentified=0usize;
    let mut missing_catalog_record=0usize;
    for n in notes{
        let loc=&n["identity_candidates"];
        let Some(loc)=loc.as_array().filter(|v|v.len()==1).and_then(|v|v.first())else{unidentified+=1;continue;};
        let key=(loc["group_id"].as_u64(),loc["item_key"].as_str().context("Indexed key")?.to_owned());
        if key.0!=(if kind=="group"{Some(library_id)}else{None}){continue;}
        let Some(rows)=by_key.get(&key)else{missing_catalog_record+=1;continue;};
        indexed.push((n,loc,rows.as_slice()));
    }
    let mut by_title_idx=BTreeMap::<String,Vec<usize>>::new();
    let mut by_doi_idx=BTreeMap::<String,Vec<usize>>::new();
    for (idx,(_,_,rows)) in indexed.iter().enumerate(){
        for r in *rows{
            let data=&r["data"];
            if let Some(t)=text(&data["title"]).map(norm){by_title_idx.entry(t).or_default().push(idx);}
            if let Some(d)=text(&data["DOI"]).map(doi){by_doi_idx.entry(d).or_default().push(idx);}
        }
    }
    let refs=references.as_array().context("references must be an array")?;
    ensure!(refs.len()<=500,"Batch size exceeds 500 references");
    let complete=index["scan_complete"]==true&&catalog["pagination_complete"]==true&&catalog["local_version_consistent"]==true&&unidentified==0&&missing_catalog_record==0;
    let mut results=Vec::with_capacity(refs.len());
    let mut counts=BTreeMap::<&str,usize>::new();
    for ref_item in refs{
        let title=norm(text(&ref_item["title"]).context("Actual original source title required")?);
        let date=text(&ref_item["year"]).context("Actual source year string required")?;
        ensure!(date.len()==4&&date.bytes().all(|b|b.is_ascii_digit()),"Original four-digit year required");
        let item_type=text(&ref_item["item_type"]).context("Explicit original publication type required")?;
        let authors=ref_item["authors"].as_array().filter(|v|!v.is_empty()&&v.iter().all(|v|text(v).is_some())).context("Original full author names required")?
            .iter().map(|v|norm(v.as_str().unwrap())).collect::<Vec<_>>();
        let expected_doi=text(&ref_item["doi"]).map(doi);

        let mut hit_indices=BTreeSet::new();
        if let Some(is)=by_title_idx.get(&title){hit_indices.extend(is.iter().copied());}
        if let Some(ed)=&expected_doi{
            if let Some(is)=by_doi_idx.get(ed){hit_indices.extend(is.iter().copied());}
        }
        let mut candidates=Vec::new();
        for idx in hit_indices{
            let (n,loc,rows)=indexed[idx];
            for r in rows{
                let data=&r["data"];
                let d=text(&data["DOI"]).map(doi);
                let same_doi=expected_doi.as_ref().is_some_and(|s|d.as_ref()==Some(s));
                let same_title=text(&data["title"]).is_some_and(|s|norm(s)==title);
                if !same_doi&&!same_title{continue;}
                let same_author=author_tokens(&data["creators"]).as_ref()==Some(&authors);
                let same_year=text(&data["date"]).and_then(year).as_deref()==Some(date);
                let same_type=data["itemType"]==item_type;
                let full=same_title&&same_author&&same_year&&same_type&&expected_doi.as_ref().is_none_or(|s|d.as_ref()==Some(s));
                let relative=n["relative_path"].as_str().context("Indexed note relative path")?;
                let p=contained(&root,&root.join(portable(relative)?))?;
                let current=inspect_note(&p,&root)?;
                ensure!(current["file"]==n["file"]&&current["identity_candidates"]==n["identity_candidates"],"Indexed note changed; refresh library index");
                candidates.push(json!({"relative_path":relative,"note":current["file"],"original_item_locator":loc,
                    "raw_zotero_record":r,"same_doi":same_doi,"same_title":same_title,"same_authors":same_author,
                    "same_year":same_year,"same_item_type":same_type,"all_bibliographic_fields_equal":full,
                    "publication_version_review":"pending"}));
            }
        }
        let status=if candidates.is_empty(){if complete{"absent_in_bound_snapshot"}else{"unavailable"}}
            else if candidates.len()!=1||candidates[0]["all_bibliographic_fields_equal"]!=true{"ambiguous"}
            else{"unique_bibliographic_candidate_requires_version_review"};
        *counts.entry(status).or_insert(0)+=1;
        results.push(json!({"reference":ref_item,"status":status,"candidates":candidates,"match_confirmed":false}));
    }
    ensure!(check_ledger::bind_file(index_path)?==ib&&check_ledger::bind_file(catalog_path)?==cb,"Library evidence changed");
    Ok(json!({
        "schema_version":1,"index":ib,"catalog":cb,
        "scope_complete_at_capture":complete,"unidentified_note_count":unidentified,"missing_catalog_record_count":missing_catalog_record,
        "summary":{
            "total":results.len(),
            "unique_bibliographic_candidate_requires_version_review":counts.get("unique_bibliographic_candidate_requires_version_review").copied().unwrap_or(0),
            "ambiguous":counts.get("ambiguous").copied().unwrap_or(0),
            "absent_in_bound_snapshot":counts.get("absent_in_bound_snapshot").copied().unwrap_or(0),
            "unavailable":counts.get("unavailable").copied().unwrap_or(0),
        },
        "results":results,"source_fidelity":"not_assessed","boundary":BOUNDARY,
    }))
}
#[cfg(test)]
mod full_catalog_tests {
    use super::*;

    #[test]
    fn metadata_without_type_matches_localized_note_identity() {
        let reference = json!({"title":"Wave dynamics", "authors":["Dana Example"], "year":2024});
        let note = json!({"题名":"Wave dynamics", "作者":["Dana Example"], "年份":2024, "类型":"期刊论文"});
        assert_eq!(metadata_key(&reference), metadata_key(&note));
        assert_eq!(metadata_type(&reference), None);
        assert_eq!(metadata_type(&note), Some("journalArticle"));
    }

    #[test]
    fn multiple_confirmed_footers_remain_review_candidates() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join(".obsidian")).unwrap();
        fs::write(root.path().join("Ambiguous.md"), concat!(
            "# Paper\n\n## [Zotero Item](zotero://select/library/items/ABC12345)\n\n",
            "## [Zotero Item](zotero://select/library/items/DEF67890)\n",
        )).unwrap();
        let uri = "zotero://select/library/items/ABC12345";
        let mut report = json!({"references":[{"reference":{},"uri":uri,"candidates":[{"uri":uri}]}]});
        add_vault_reference_matches(root.path(), &mut report, None).unwrap();
        let decision = &report["references"][0];
        assert_eq!(decision["vault_status"], "needs_review");
        assert_eq!(decision["vault_candidates"], json!(["Ambiguous.md"]));
        assert!(decision["vault_relative"].is_null());
    }

    #[test]
    fn strong_identifiers_do_not_override_conflicts() {
        let item = json!({"key":"ABC12345","library":{"type":"user","id":9},"data":{
            "key":"ABC12345","itemType":"journalArticle","title":"Research article with a descriptive title",
            "date":"2024","DOI":"10.1000/a","abstractNote":"Compare arXiv:2401.00001",
            "creators":[{"creatorType":"author","name":"Dana Example"}]
        }});
        let preprint = json!({"key":"BCD12345","library":{"type":"user","id":9},"data":{
            "key":"BCD12345","itemType":"preprint","title":"Preprint work","archiveID":"2401.00001v2"
        }});
        let mut entries = json!([
            {"doi":"10.1000/a","item_type":"journalArticle"},
            {"doi":"10.1000/a","item_type":"journalArticle","title":"Different title"},
            {"doi":"10.1000/a"},
            {"arxiv":"2401.00001v2","item_type":"preprint"},
            {"arxiv_id":"2401.00001v1","item_type":"preprint"},
            {"title":"Research article with a descriptive title.","authors":["Dana Example"],"year":2025},
            {"title":"Unrelated work"},
            {"doi":"10.1000/a","year":2024},
            {"doi":"10.1000/a","year":2023},
            {"doi":"10.1000/a","year":2024,"item_type":"preprint"}
        ]);
        let mut catalog = json!({"items":[item, preprint]});
        let report = match_zotero_catalogs(std::slice::from_ref(&catalog), &entries).unwrap();
        let statuses: Vec<_> = report["references"].as_array().unwrap().iter()
            .map(|decision| decision["status"].as_str().unwrap()).collect();
        assert_eq!(statuses, ["matched","needs_review","needs_review","matched","needs_review","needs_review","unmatched",
            "matched","needs_review","needs_review"]);
        assert_eq!(report["references"][3]["candidates"].as_array().unwrap().len(), 1);
        catalog["items"][1]["data"]["DOI"] = json!("10.1000/formal");
        entries[0]["year"] = json!(2020);
        let report = match_zotero_catalogs(&[catalog], &entries).unwrap();
        assert_eq!(report["references"][0]["status"], "needs_review");
        assert_eq!(report["references"][3]["status"], "needs_review");
    }

    #[test]
    fn rhode_reference_six_links_both_editions_and_blocks_conflicts() {
        let source_line = concat!(
            "6. Ern, M., Preusse, P., Alexander, M. J., and Warner, C. D.: ",
            "Absolute values of gravity wave momentum flux derived from satellite data, ",
            "J. Geophys. Res.-Atmos., 109, ",
            "[https://doi.org/10.1029/2004JD004752](https://doi.org/10.1029/2004JD004752), 2004. ^ref-6"
        );
        let references = json!([{"anchor":"^ref-6", "doi":"10.1029/2004JD004752",
            "text":source_line.trim_start_matches("6. ").trim_end_matches(" ^ref-6"),
            "source_line":source_line}]);
        let item = json!({"key":"EH4ZJX4A","library":{"type":"user","id":9},"data":{
            "key":"EH4ZJX4A","itemType":"journalArticle","date":"2004","DOI":"10.1029/2004JD004752",
            "title":"Absolute values of gravity wave momentum flux derived from satellite data"
        }});
        let catalog = json!({"items":[item.clone()]});
        let project = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let root = tempfile::Builder::new().prefix(".tmp-rhode-links-").tempdir_in(project).unwrap();
        fs::create_dir(root.path().join(".obsidian")).unwrap();
        let filename = "2004-Ern et al-Absolute values of gravity wave momentum flux derived from satellite data.md";
        let uri = "zotero://select/library/items/EH4ZJX4A";
        let vault_note = format!("---\nDOI: 10.1029/2004JD004752\n---\n# Wave momentum flux\n\n## [Zotero Item]({uri})\n");
        fs::write(root.path().join(filename), &vault_note).unwrap();
        let mut report = match_zotero_catalogs(std::slice::from_ref(&catalog), &references).unwrap();
        add_vault_reference_matches(root.path(), &mut report, None).unwrap();
        assert_eq!(report["references"][0]["uri"], uri);
        assert_eq!(report["references"][0]["vault_relative"], filename);
        for heading in ["## 18 References", "## 18 参考文献"] {
            let note = format!("# Paper\n\n{heading}\n{source_line}\n");
            let linked = link_zotero_references(&note, &report).unwrap();
            let citation = source_line.strip_prefix("6. ").unwrap().strip_suffix(" ^ref-6").unwrap()
                .replace("[https://doi.org/10.1029/2004JD004752](https://doi.org/10.1029/2004JD004752)",
                    "https://doi.org/10.1029/2004JD004752");
            let target = filename.strip_suffix(".md").unwrap();
            let expected_line = format!("6. [[{target}|{citation}]] [https://doi.org/10.1029/2004JD004752](https://doi.org/10.1029/2004JD004752) ^ref-6");
            assert_eq!(linked, format!("# Paper\n\n{heading}\n{expected_line}\n"));
            assert_eq!(link_zotero_references(&linked, &report).unwrap(), linked);
            let legacy = note.replace(" ^ref-6", &format!(" [Zotero]({uri}) [[{filename}|Obsidian]] ^ref-6"));
            assert_eq!(link_zotero_references(&legacy, &report).unwrap(), linked);
            let legacy_without_zotero = note.replace(" ^ref-6", &format!(" [[{filename}|Obsidian]] ^ref-6"));
            let mut legacy_report = report.clone();
            legacy_report["references"][0]["reference"]["source_line"] =
                json!(legacy_without_zotero.lines().last().unwrap());
            assert_eq!(link_zotero_references(&legacy_without_zotero, &legacy_report).unwrap(), linked);
            let derived = references_from_markdown(&note).unwrap();
            assert_eq!(derived[0]["doi"], "10.1029/2004jd004752");
            let mut derived_report = match_zotero_catalogs(std::slice::from_ref(&catalog), &derived).unwrap();
            add_vault_reference_matches(root.path(), &mut derived_report, None).unwrap();
            assert_eq!(link_zotero_references(&note, &derived_report).unwrap(), linked);
        }
        for (field, value) in [("year", json!(2024)), ("item_type", json!("preprint")), ("title", json!("Different title"))] {
            let mut conflicting = references.clone();
            conflicting[0][field] = value;
            let mut report = match_zotero_catalogs(std::slice::from_ref(&catalog), &conflicting).unwrap();
            add_vault_reference_matches(root.path(), &mut report, None).unwrap();
            assert_eq!(report["references"][0]["status"], "needs_review");
            assert!(report["references"][0]["vault_relative"].is_null());
        }
        let mut duplicate = item;
        duplicate["library"] = json!({"type":"group","id":37});
        duplicate["data"]["date"] = json!("2003");
        let mut report = match_zotero_catalogs(&[catalog, json!({"items":[duplicate]})], &references).unwrap();
        add_vault_reference_matches(root.path(), &mut report, None).unwrap();
        assert_eq!(report["references"][0]["status"], "needs_review");
        assert!(report["references"][0]["vault_relative"].is_null());
        let note = format!("# Paper\n\n## 18 References\n{source_line}\n");
        assert_eq!(link_zotero_references(&note, &report).unwrap(), note);
        fs::write(root.path().join("duplicate.md"), vault_note).unwrap();
        let one = json!({"items":[{"key":"EH4ZJX4A","library":{"type":"user","id":9},"data":{
            "key":"EH4ZJX4A","itemType":"journalArticle","date":"2004","DOI":"10.1029/2004JD004752"
        }}]});
        let mut report = match_zotero_catalogs(&[one], &references).unwrap();
        add_vault_reference_matches(root.path(), &mut report, None).unwrap();
        assert_eq!(report["references"][0]["vault_status"], "needs_review");
        assert!(report["references"][0]["vault_relative"].is_null());
    }

    #[test]
    fn attaches_only_unique_version_matched_items_and_checks_coverage() {
        let item = |kind: &str, id: u64, key: &str| json!({
            "key":key, "library":{"type":kind,"id":id},
            "data":{"key":key, "title":"Citation identity", "itemType":"journalArticle",
                "date":"2024", "creators":[{"creatorType":"author","firstName":"Dana","lastName":"Example"}]}
        });
        let personal = json!({"items":[item("user", 9, "ABC12345")]});
        let group = json!({"items":[item("group", 15, "BCD12345")]});
        let line = "1. Example. Citation identity (2024). ^ref-1";
        let note = format!("# Paper\n\n## References\n{line}\n");
        let refs = json!([{"anchor":"^ref-1", "source_line":line, "title":"Citation identity",
            "item_type":"journalArticle", "year":"2024", "authors":["Dana Example"]}]);
        let matched = match_zotero_catalogs(std::slice::from_ref(&personal), &refs).unwrap();
        let linked = link_zotero_references(&note, &matched).unwrap();
        assert!(!linked.contains("[Zotero]("));
        assert_eq!(link_zotero_references(&linked, &matched).unwrap(), linked);
        let odd_line = "1. Example. Citation identity (2024).\t^REF1  ";
        let odd_note = format!("# Paper\n\nProse. ^ref-99\n\n## References\n{odd_line}\n");
        let mut odd_report = matched.clone();
        odd_report["references"][0]["reference"]["anchor"] = json!("^REF1");
        odd_report["references"][0]["reference"]["source_line"] = json!(odd_line);
        let odd_linked = link_zotero_references(&odd_note, &odd_report).unwrap();
        assert!(odd_linked.contains("ABC12345)\t^REF1  "));
        assert!(link_zotero_references(&(note.clone() + "2. Another. ^ref-2\n"), &matched).is_err());
        let duplicate = match_zotero_catalogs(&[personal, group], &refs).unwrap();
        assert_eq!(duplicate["references"][0]["status"], "needs_review");
        assert_eq!(duplicate["references"][0]["candidates"].as_array().unwrap().len(), 2);
        assert_eq!(link_zotero_references(&note, &duplicate).unwrap(), note);
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn exact_footer_not_cited_zotero_uri(){
        let root=tempfile::tempdir().unwrap();let p=root.path().join("note.md");
        fs::write(&p,"---\n年份: 2020\n---\n[Zotero 原条目](zotero://select/library/items/OTHER001)\n\n[Zotero 原条目](zotero://select/library/items/ACTUAL01)\n").unwrap();
        let r=inspect_note(&p,root.path()).unwrap();
        assert_eq!(r["identity_candidates"].as_array().unwrap().len(),1);
        assert_eq!(r["identity_candidates"][0]["item_key"],"ACTUAL01");
        assert_eq!(parse_uri("zotero://select/groups/10/items/ACTUAL01"),Some((Some(10),"ACTUAL01".into())));
    }
    #[test]
    fn prose_index_skips_unrelated_rich_table_yaml_and_never_promotes_table_links(){
        let root=tempfile::tempdir().unwrap();
        let good=root.path().join("with-table-and-footer.md");
        fs::write(&good,"---\n年份: 2020\n---\n~~~rich-table\nnot: [valid\n~~~\n\n---\n\n## [Zotero原条目](zotero://select/library/items/GOOD0001)\n").unwrap();
        let r=inspect_note(&good,root.path()).unwrap();
        assert_eq!(r["status"],"item_locator_found");
        assert_eq!(r["identity_candidates"][0]["item_key"],"GOOD0001");

        let bad=root.path().join("table-only.md");
        fs::write(&bad,"~~~rich-table\n## [Zotero原条目](zotero://select/library/items/BAD00001)\n~~~\n").unwrap();
        let r=inspect_note(&bad,root.path()).unwrap();
        assert_eq!(r["status"],"item_locator_missing");
        assert_eq!(r["identity_candidates"],json!([]));
    }
    #[test]
    fn historical_notes_with_html_anchors_media_and_inequalities_index_cleanly(){
        let root=tempfile::tempdir().unwrap();
        let note=root.path().join("historical.md");
        fs::write(&note,concat!(
            "---\n年份: 2022\n---\n",
            "<a id=\"q53-table01\"></a>\n\n",
            "Comparison B,C<A，后续说明。\n\n",
            "<video controls preload=\"metadata\" src=\"文献/attachments/v.mp4\"></video>\n\n",
            "<tr><td><img alt=\"图\" src=\"../img.png\" /></td></tr>\n\n",
            "---\n\n",
            "## [Zotero原条目](zotero://select/library/items/HIST0001)\n"
        )).unwrap();
        let r=inspect_note(&note,root.path()).unwrap();
        assert_eq!(r["status"],"item_locator_found");
        assert_eq!(r["identity_candidates"][0]["item_key"],"HIST0001");
    }
    #[test]
    fn comments_and_delimited_spans_hide_fake_headings_and_reject_unclosed_markup(){
        let root=tempfile::tempdir().unwrap();
        let commented=root.path().join("commented.md");
        fs::write(&commented,concat!(
            "<!--\n## [Zotero原条目](zotero://select/library/items/FAKE0001)\n-->\n",
            "%% ## [Zotero原条目](zotero://select/library/items/FAKE0002) %%\n",
            "`\n## [Zotero原条目](zotero://select/library/items/FAKE0003)\n`\n\n",
            "## [Zotero原条目](zotero://select/library/items/REAL0001)\n"
        )).unwrap();
        let r=inspect_note(&commented,root.path()).unwrap();
        assert_eq!(r["status"],"item_locator_found");
        assert_eq!(r["identity_candidates"].as_array().unwrap().len(),1);
        assert_eq!(r["identity_candidates"][0]["item_key"],"REAL0001");

        let unclosed=root.path().join("unclosed.md");
        fs::write(&unclosed,"<!-- unclosed comment\n## [Zotero原条目](zotero://select/library/items/REAL0001)\n").unwrap();
        let err=inspect_note(&unclosed,root.path()).unwrap_err();
        assert!(format!("{err:#}").contains("MAP_UNCLOSED_MARKUP"));
    }
    #[test]
    fn batch_match_and_directory_fingerprint_caching_work(){
        let dir=tempfile::tempdir().unwrap();
        let vault=dir.path().join("vault");
        fs::create_dir_all(vault.join(".obsidian")).unwrap();
        fs::create_dir_all(vault.join("文献")).unwrap();
        let n1=vault.join("文献/A.md");
        fs::write(&n1,"---\n年份: 2023\n---\n正文。\n\n## [Zotero原条目](zotero://select/library/items/ABCD1234)\n").unwrap();
        let idx_path=dir.path().join("index.json");
        let idx=index(&vault,"文献",&json!([]),Some(99),|_,_,_|{}).unwrap();
        let idx_bytes=serde_json::to_vec_pretty(&idx).unwrap();
        fs::write(&idx_path,&idx_bytes).unwrap();
        let cached=index_cached(&vault,"文献",&json!([]),Some(99),&idx_path,|_,_,_|panic!("should hit cache")).unwrap();
        assert_eq!(cached["cache_hit"],true);

        let cat_path=dir.path().join("catalog.json");
        let cat=json!({
            "schema_version":1,"library":{"type":"user","id":99},
            "pagination_complete":true,"local_version_consistent":true,
            "items":[{"key":"ABCD1234","library":{"type":"user","id":99},"data":{"key":"ABCD1234","itemType":"journalArticle","title":"Alpha Homology","date":"2023-01-01","DOI":"10.1000/a","creators":[{"creatorType":"author","firstName":"Alice","lastName":"Smith"}]}}]
        });
        fs::write(&cat_path,serde_json::to_vec_pretty(&cat).unwrap()).unwrap();
        let batch=match_references_batch(&idx_path,None,&cat_path,None,&json!([
            {"title":"Alpha Homology","year":"2023","item_type":"journalArticle","authors":["Alice Smith"],"doi":"10.1000/a"},
            {"title":"Missing Paper","year":"2022","item_type":"preprint","authors":["Bob Lee"]}
        ])).unwrap();
        assert_eq!(batch["summary"]["total"],2);
        assert_eq!(batch["results"][0]["status"],"unique_bibliographic_candidate_requires_version_review");
        assert_eq!(batch["results"][1]["status"],"absent_in_bound_snapshot");
    }
}
