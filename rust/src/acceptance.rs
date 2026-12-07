//! Read-only mechanical acceptance. Every check binds to actual note bytes,
//! declared source files and the running native engine, never model assertions.
use crate::{files,inventory,presentation,properties,validate,normalize,ENGINE_VERSION};
use anyhow::{ensure,Context,Result};
use regex::Regex;
use serde_json::{json,Map,Value};
use std::{collections::{BTreeMap,BTreeSet,HashMap},fs,path::{Path,PathBuf,Component},sync::OnceLock};

fn compile_rx(pat:&str)->Regex{Regex::new(pat).expect("acceptance regex")}
macro_rules! rx{($pat:expr)=>{{static R:OnceLock<Regex>=OnceLock::new();R.get_or_init(||compile_rx($pat))}}}
const KINDS:&[&str]=&["header","heading","list","metadata","paragraph","translator_note","figure","formula","table","reference","bibliography","zotero_link"];
const FIELDS:&[&str]=&["schema_version","sources","required_units","required_anchors","counts","table_dimensions","resources","plan_sha256","tex_structure","section_delivery","table_delivery","diagram_context"];
fn hash(v:&Value)->String{files::digest(&serde_json::to_vec(v).expect("JSON value"))}
fn text(v:&Value)->bool{v.as_str().is_some_and(|s|!s.trim().is_empty())}
fn digest(v:&Value)->bool{v.as_str().is_some_and(|s|rx!(r"^[a-f0-9]{64}$").is_match(s))}
fn n(v:&Value)->Option<usize>{v.as_u64().and_then(|v|usize::try_from(v).ok())}
fn scope(v:&Value)->bool{v.as_str().is_some_and(|s|rx!(r"^(?:main|supplement:[A-Za-z0-9][A-Za-z0-9_.-]*)$").is_match(s))}
fn extras(v:&Value,allowed:&[&str])->Value{
    json!(v.as_object().map(|m|m.keys().filter(|k|!allowed.contains(&k.as_str())).collect::<Vec<_>>()).unwrap_or_default())
}
fn stage(code:&str)->&'static str{
    if code=="SOURCE_FIDELITY"{"translation_review"}
    else if ["GAP","SPACING","HARD_BREAK"].iter().any(|s|code.contains(*s)){"spacing"}
    else if code.starts_with("RESOURCE")||code.starts_with("REMOTE_RESOURCE"){"resources"}
    else if code.starts_with("BIBLIOGRAPHY")||code.starts_with("CITATION"){"citations"}
    else if code.contains("ANCHOR")||code=="INTERNAL_TARGET"||code.starts_with("OBJECT_LINK_"){"internal_links"}
    else if ["QUANTITY","PERCENT","MATH","FORMULA","DEGREE","EQUATION"].iter().any(|s|code.contains(*s)){"math_formatting"}
    else if code.contains("FIGURE")||code.contains("CROP"){"figures"}
    else if code.contains("TABLE")||code.contains("RICH"){"tables"}
    else if code.starts_with("HEADING"){"headings"}
    else if ["FRONTMATTER","HEADER","AUTHOR","AFFILIATION"].iter().any(|s|code.starts_with(*s)){"metadata"}
    else if ["UNIT_","RENDER","OUTPUT_HASH","UNMAPPED","UNBOUND"].iter().any(|s|code.starts_with(*s)){"assembly"}
    else if ["SOURCE","CONTRACT","REQUIRED","PLAN_HASH","OBJECT_COUNT","SCHEMA","UNIQUE_UNIT"].iter().any(|s|code.starts_with(*s)){"source_coverage"}
    else{"markdown_structure"}
}
// Resolve existing path prefixes, including dangling links, without assuming
// missing targets are inside the vault. Limit link traversals and reject cycles.
pub(crate) fn resolve(p:&Path)->Result<PathBuf>{
    fn inner(p:&Path,depth:usize)->Result<PathBuf>{
        ensure!(depth<40,"Too many symbolic links");
        let absolute=if p.is_absolute(){p.to_path_buf()}else{std::env::current_dir()?.join(p)};
        let mut result=PathBuf::new();
        for c in absolute.components(){
            match c{
                Component::Prefix(v)=>result.push(v.as_os_str()),
                Component::RootDir=>result.push(c.as_os_str()),
                Component::CurDir=>{},
                Component::ParentDir=>{result.pop();},
                Component::Normal(name)=>{
                    result.push(name);
                    match fs::symlink_metadata(&result){
                        Ok(m) if m.file_type().is_symlink()=>{
                            let target=fs::read_link(&result)?;
                            result=inner(&if target.is_absolute(){target}else{result.parent().context("symbolic link parent")?.join(target)},depth+1)?;
                        }
                        Ok(_)=>{result=files::canonical(&result)?;}
                        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{},
                        Err(e)=>return Err(e.into()),
                    }
                }
            }
        }Ok(result)
    }inner(p,0)
}
struct Audit{
    path:PathBuf,root:PathBuf,checks:Vec<Value>,prompts:Vec<Value>,hashes:HashMap<PathBuf,String>,
}
impl Audit{
    fn check(&mut self,code:&str,location:&str,expected:Value,actual:Value,passed:Option<bool>)->bool{
        let ok=passed.unwrap_or(expected==actual);
        self.checks.push(json!({"code":code,"location":location,"expected":expected,"actual":actual,"status":if ok{"pass"}else{"fail"}}));ok
    }
    fn shape(&mut self,ok:bool,location:&str,expected:&str)->bool{
        if !ok{self.check("SCHEMA",location,json!(expected),json!("missing or invalid"),Some(false));}ok
    }
    fn hash_file(&mut self,p:&Path)->Result<String>{
        let p=resolve(p)?;
        if let Some(v)=self.hashes.get(&p){return Ok(v.clone());}
        let observed=files::snapshot(&p)?["sha256"].as_str().context("file digest")?.to_owned();
        self.hashes.insert(p,observed.clone());Ok(observed)
    }
    fn canonical_format(&mut self,raw:&str,options:normalize::Options)->Result<()>{
        let result=normalize::normalize_with_options(raw,options)?;
        let mut blocked=false;
        for issue in result["unresolved"].as_array().context("normalizer unresolved")?{
            let code=issue["code"].as_str().context("normalizer issue code")?;
            if code.starts_with("UNCLOSED_")||code=="INTERACTING_RULES"{
                blocked=true;self.check(code,&format!("line {}",issue["line"]),json!("complete, stable parse"),issue["message"].clone(),Some(false));
            }else if issue["severity"]!="info"{let mut v=issue.clone();v["status"]=json!("pending");self.prompts.push(v);}
        }
        let changes=result["changes"].as_array().context("normalizer changes")?;
        if changes.is_empty(){
            self.check("CANONICAL_FORMAT","candidate",json!("verified fixed point"),json!(if blocked{"parse incomplete"}else{"verified fixed point"}),Some(!blocked&&result["idempotent"]==true));
        }else{
            for change in changes{
                self.check("CANONICAL_FORMAT",&format!("line {}, column {}",change["line"],change["column"]),change["after"].clone(),change["before"].clone(),Some(false));
                let check=self.checks.last_mut().unwrap();
                for k in ["rule","stage","line","column"]{check[k]=change[k].clone();}
            }
        }Ok(())
    }
    fn resource(&mut self,href:&str,line:usize,syntax:&str,hashes:&Map<String,Value>,presence_only:bool){
        let loc=format!("line {line}: {href}");
        let attempt=(||->Result<()>{
            let name=if syntax=="markdown"{
                let scheme=rx!(r"^[A-Za-z][A-Za-z0-9+.-]*:").find(href).map(|m|m.as_str());
                if scheme.is_some_and(|s|s.eq_ignore_ascii_case("http:")||s.eq_ignore_ascii_case("https:")){
                    if let Some((_,host))=href.split_once("://"){
                        if !host.split(['/', '?','#']).next().unwrap_or("").is_empty(){
                            self.prompts.push(json!({"code":"REMOTE_RESOURCE","location":loc,"status":"pending"}));
                            if let Some(v)=hashes.get(href){self.check("RESOURCE_HASH",&loc,v.clone(),json!("remote resource"),Some(false));}
                            return Ok(());
                        }
                    }
                }
                if scheme.is_some()||href.starts_with("//"){
                    self.check("RESOURCE_BOUNDARY",&loc,json!("within resource root"),json!("None"),Some(false));return Ok(());
                }
                percent_encoding::percent_decode_str(href.split(['?','#']).next().unwrap_or("")).decode_utf8()?.into_owned()
            }else{href.split('#').next().unwrap_or("").to_owned()};
            let path=Path::new(&name);
            let invalid=name.is_empty()||name.contains('\\')||name.contains('\0')||path.is_absolute()||
                rx!(r"^[A-Za-z]:").is_match(&name)||name.starts_with("//");
            let resolved=if invalid{None}else{Some(resolve(&self.root.join(path))?)};
            let actual=resolved.as_ref().map(|p|p.to_string_lossy().into_owned()).unwrap_or("None".into());
            let within=resolved.as_ref().is_some_and(|p|p.starts_with(&self.root));
            if !self.check("RESOURCE_BOUNDARY",&loc,json!("within resource root"),json!(actual),Some(within)){return Ok(());}
            let p=resolved.unwrap();
            if presence_only{
                if !p.is_file(){self.check("RESOURCE_FILE",&loc,json!("existing file"),json!(p),Some(false));}
                return Ok(());
            }
            if !self.check("RESOURCE_FILE",&loc,json!(true),json!(p.is_file()),None){return Ok(());}
            let actual=self.hash_file(&p)?;
            if let Some(expected)=hashes.get(href){self.check("RESOURCE_HASH",&loc,expected.clone(),json!(actual),None);}
            else{self.check("RESOURCE_FINGERPRINT",&loc,json!("readable SHA-256"),json!(actual),Some(true));}
            Ok(())
        })();
        if let Err(e)=attempt{self.check("RESOURCE_READ",&loc,json!("readable path"),json!(e.to_string()),Some(false));}
    }
    fn sources(&mut self,sources:&Value)->Map<String,Value>{
        if !self.shape(sources.as_object().is_some_and(|s|!s.is_empty()),"sources","nonempty source mapping"){return Map::new();}
        let sources=sources.as_object().unwrap();
        for(id,source)in sources{
            let loc=format!("sources.{id}");
            if !self.shape(!id.trim().is_empty()&&source.is_object()&&text(&source["path"])&&digest(&source["sha256"]),&loc,"source ID, file path and SHA-256"){continue;}
            let path=self.path.parent().unwrap_or(Path::new(".")).join(source["path"].as_str().unwrap());
            let observed=self.hash_file(&path).unwrap_or_else(|e|e.to_string());
            self.check("SOURCE_HASH",&loc,source["sha256"].clone(),json!(observed),None);
        }sources.clone()
    }
    fn units(&mut self,units:&Value,sources:&Map<String,Value>,rendering:&Value,raw:&str,contract:&Value,inv:&inventory::Inventory){
        if !self.shape(units.is_array(),"required_units","array"){return;}
        let units=units.as_array().unwrap();
        let mut expected=Vec::new();let mut seen=BTreeSet::new();let mut duplicate=BTreeSet::new();
        for(i,u)in units.iter().enumerate(){
            let loc=format!("required_units[{i}]");
            if !self.shape(u.is_object()&&text(&u["unit_id"]),&loc,"unit with ID"){continue;}
            self.check("UNIT_FIELDS",&loc,json!([]),extras(u,&["unit_id","kind","source","scope","anchor"]),None);
            if let Some(v)=u.get("scope"){self.shape(scope(v),&loc,"main or named supplement scope");}
            let s=&u["source"];
            let ok=u["kind"].as_str().is_some_and(|k|KINDS.contains(&k))&&s.is_object()&&
                s["source_id"].as_str().is_some_and(|id|sources.contains_key(id))&&
                (text(&s["locator"])||s["locator"].as_object().is_some_and(|m|!m.is_empty()));
            self.shape(ok,&loc,"kind and locator in known source");
            let id=u["unit_id"].as_str().unwrap();if !seen.insert(id){duplicate.insert(id);}expected.push(id);
        }
        self.check("UNIQUE_UNIT_IDS","required_units",json!([]),json!(duplicate),None);
        if rendering.is_null()&&units.is_empty(){return;}
        if !self.shape(rendering.is_object()&&rendering["mapping"].is_array(),"rendering","rendered unit mapping"){return;}
        self.check("RENDER_STATUS","rendering.status",json!("rendered"),rendering["status"].clone(),None);
        self.check("RENDER_SCHEMA","rendering.schema_version",json!(1),rendering["schema_version"].clone(),Some(rendering["schema_version"].as_u64()==Some(1)));
        self.check("OUTPUT_HASH","rendering.output_sha256",json!(files::digest(raw.as_bytes())),rendering["output_sha256"].clone(),None);
        if let Some(h)=contract.get("plan_sha256"){self.check("PLAN_HASH","rendering.plan_sha256",h.clone(),rendering["plan_sha256"].clone(),None);}
        let mapping=rendering["mapping"].as_array().unwrap();
        self.check("UNIT_ORDER","rendering.mapping",json!(expected),json!(mapping.iter().map(|e|&e["unit_id"]).collect::<Vec<_>>()),None);
        let lines:Vec<_>=raw.split('\n').collect();let mut offsets=vec![0];for line in lines.iter().take(lines.len().saturating_sub(1)){offsets.push(offsets.last().unwrap()+line.chars().count()+1);}
        let mut prev=0;
        if lines.first().is_some_and(|s|s.trim()=="---")&&mapping.first().is_some_and(|e|e.is_object()&&e["start_line"]!=1){
            if let Some(close)=lines.iter().enumerate().skip(1).find_map(|(i,s)|matches!(s.trim(),"---"|"...").then_some(i)){prev=close+1;}
        }
        for(i,entry)in mapping.iter().enumerate(){
            let loc=format!("rendering.mapping[{i}]");
            if !self.shape(entry.is_object(),&loc,"mapping entry"){continue;}
            if let Some(u)=units.get(i).filter(|u|u.is_object()){
                for (field,code)in[("source","UNIT_SOURCE"),("kind","UNIT_KIND"),("scope","UNIT_SCOPE")]{if let Some(v)=u.get(field){self.check(code,&loc,v.clone(),entry[field].clone(),None);}}
            }
            let (start,end)=(n(&entry["start_line"]),n(&entry["end_line"]));
            let valid=start.zip(end).is_some_and(|(a,b)|prev<a&&a<=b&&b<=lines.len());
            if !self.check("UNIT_SPAN",&loc,json!(format!("{prev} < start <= end <= {}",lines.len())),json!([entry["start_line"],entry["end_line"]]),Some(valid)){continue;}
            let (start,end)=(start.unwrap(),end.unwrap());
            self.check("UNMAPPED_CONTENT",&loc,json!(false),json!(lines[prev..start-1].iter().any(|s|!s.trim().is_empty())),None);prev=end;
            let snippet=lines[start-1..end].join("\n");
            self.check("UNIT_NONEMPTY",&loc,json!(true),json!(!snippet.trim().is_empty()),None);
            if let Some(u)=units.get(i).filter(|u|u.is_object()){
                if let Some(v)=u.get("anchor"){
                    if self.shape(text(v),&loc,"block anchor"){
                        let id=v.as_str().unwrap();let id=id.strip_prefix('^').unwrap_or(id);let actual=inv.anchors.get(id);
                        self.check("UNIT_ANCHOR",&loc,json!(format!("{id} on lines {start}..{end}")),json!(actual),Some(actual.is_some_and(|v|start<=*v&&*v<=end)));
                    }
                }
                if let Some(kind)=u["kind"].as_str().filter(|k|KINDS.contains(k)){
                    let has=inv.events.range(start..=end).any(|(_,es)|es.iter().any(|(k,a)|*k==kind&&*a>=start));
                    self.check("UNIT_OBJECT",&loc,json!(kind),json!(if has{"matching active syntax"}else{"missing syntax"}),Some(has));
                }
            }
            if entry.get("start_offset").is_some()||entry.get("end_offset").is_some(){
                let expected=json!([offsets[start-1],offsets[end-1]+lines[end-1].chars().count()]);let actual=json!([entry["start_offset"],entry["end_offset"]]);
                self.check("UNIT_OFFSETS",&loc,expected,actual,None);
            }
            self.check("UNIT_HASH",&loc,json!(files::digest(snippet.as_bytes())),entry["sha256"].clone(),None);
        }
        self.check("UNMAPPED_CONTENT","after mapping",json!(false),json!(lines[prev..].iter().any(|s|!s.trim().is_empty())),None);
    }
    fn expectations(&mut self,c:&Value,inv:&inventory::Inventory)->Map<String,Value>{
        let empty_array=json!([]);let empty_map=json!({});
        let anchors=c.get("required_anchors").unwrap_or(&empty_array);
        if self.shape(anchors.is_array(),"required_anchors","array of bare IDs"){
            for(i,id)in anchors.as_array().unwrap().iter().enumerate(){
                if self.shape(id.as_str().is_some_and(|s|rx!(r"^[A-Za-z0-9-]+$").is_match(s)),&format!("required_anchors[{i}]"),"bare anchor ID"){
                    let id=id.as_str().unwrap();self.check("REQUIRED_ANCHOR",id,json!(true),json!(inv.anchors.contains_key(id)),None);
                }
            }
        }
        let counts=c.get("counts").unwrap_or(&empty_map);
        if self.shape(counts.is_object(),"counts","object counts"){
            for(k,v)in counts.as_object().unwrap(){if self.shape(inv.counts.contains_key(k)&&n(v).is_some(),&format!("counts.{k}"),"supported nonnegative count"){
                self.check("OBJECT_COUNT",&format!("counts.{k}"),v.clone(),json!(inv.counts[k]),None);
            }}
        }
        let dims=c.get("table_dimensions").unwrap_or(&empty_map);
        if self.shape(dims.is_object(),"table_dimensions","anchor to sheet dimensions"){
            for(k,v)in dims.as_object().unwrap(){
                let valid=v.as_array().is_some_and(|a|!a.is_empty()&&a.iter().all(|r|r.as_object().is_some_and(|m|m.len()==2&&n(&r["rows"]).is_some()&&n(&r["columns"]).is_some())));
                if self.shape(valid,&format!("table_dimensions.{k}"),"nonempty sheet dimensions"){
                    self.check("TABLE_DIMENSIONS",k,v.clone(),inv.dimensions.get(k).cloned().unwrap_or(Value::Null),None);
                }
            }
        }
        let hashes=c.get("resources").unwrap_or(&empty_map);
        if !self.shape(hashes.is_object(),"resources","href to SHA-256"){return Map::new();}
        for(k,v)in hashes.as_object().unwrap(){
            self.shape(!k.trim().is_empty()&&digest(v),&format!("resources.{k}"),"href and SHA-256");
            self.check("RESOURCE_EMBEDDED",k,json!(true),json!(inv.resources.iter().any(|(href,_,_)|href==k)),None);
        }hashes.as_object().unwrap().clone()
    }
}
pub(crate) fn missing_resources(text:&str,root:&Path)->Result<Vec<Value>>{
    let mut audit=Audit{path:root.to_owned(),root:root.to_owned(),checks:vec![],prompts:vec![],hashes:HashMap::new()};
    let hashes=Map::new();
    for (href,line,syntax) in inventory::inspect(text)?.resources{
        audit.resource(&href,line,&syntax,&hashes,true);
    }
    Ok(audit.checks.into_iter().filter(|check|check["status"]=="fail").collect())
}
/// Run-local reuse of candidate-only checks. File observations belong to each audit.
#[derive(Default)]
pub(crate) struct TextCache(Option<TextAnalysis>);
struct TextAnalysis {
    digest: String,
    checks: Vec<Value>,
    prompts: Vec<Value>,
    inventory: inventory::Inventory,
}
pub fn accept(path:&Path,contract:&Value,resource_root:Option<&Path>,rendering:&Value)->Result<Value>{
    accept_cached(path,contract,resource_root,rendering,normalize::Options::default(),None,&mut TextCache::default(),&mut Map::new())
}
pub(crate) fn accept_cached(path:&Path,contract:&Value,resource_root:Option<&Path>,rendering:&Value,options:normalize::Options,source_title:Option<&str>,cache:&mut TextCache,timings:&mut Map<String,Value>)->Result<Value>{
    let mut audit=Audit{path:path.to_path_buf(),root:resource_root.unwrap_or_else(||path.parent().unwrap_or(Path::new("."))).to_path_buf(),
        checks:vec![],prompts:vec![],hashes:HashMap::new()};
    let mut fingerprints=json!({"candidate_sha256":null,"contract_sha256":if contract.is_null(){Value::Null}else{json!(hash(contract))},
        "rendering_sha256":if rendering.is_null(){Value::Null}else{json!(hash(rendering))}});
    let mut counts=BTreeMap::new();let mut coverage="not_assessed";
    let result=(||->Result<()>{
        let raw=fs::read(path)?;
        let candidate_hash=files::digest(&raw);
        fingerprints["candidate_sha256"]=json!(candidate_hash);
        let raw=std::str::from_utf8(&raw)?;
        let settings=json!([options.preserve_source_language,options.strip_display_trailing_punctuation,options.normalize_line_endings,options.translated_footer,options.preserve_math]);
        fingerprints["normalization_options"]=settings.clone();
        let cache_key=hash(&json!([candidate_hash,settings,source_title]));
        let hit=cache.0.as_ref().is_some_and(|entry|entry.digest==cache_key);
        timings.insert("text_cache_hit".into(),json!(hit));
        if !hit {
            let started=std::time::Instant::now();
            audit.canonical_format(raw,options)?;
            timings.insert("canonical_format".into(),json!(started.elapsed().as_millis()));
        }
        audit.root=resolve(&audit.root)?;
        if hit {
            let entry=cache.0.as_ref().expect("matched cache entry");
            audit.checks.clone_from(&entry.checks);
            audit.prompts.clone_from(&entry.prompts);
        } else {
            let text=raw.strip_prefix('\u{feff}').unwrap_or(raw).replace("\r\n","\n").replace('\r',"\n");
            let started=std::time::Instant::now();
            let first=text.split('\n').next().unwrap_or("").trim();
            audit.check("FRONTMATTER_PRESENT","line 1",json!("---"),json!(first),None);
            let findings=validate::validate_note(&text);
            if options.preserve_source_language && first == "---" {
                if let Err(error) = verify_source_presentation(&text, source_title) {
                    audit.check("SOURCE_EDITION_PRESENTATION", "candidate",
                        json!("source edition presentation"), json!(error.to_string()), Some(false));
                }
            }
            if first=="---"&&!findings.iter().any(|f|f.code.starts_with("FRONTMATTER")){
                let lines:Vec<_>=text.split('\n').collect();
                if let Some(end)=lines.iter().enumerate().skip(1).find_map(|(i,l)|matches!(l.trim(),"---"|"...").then_some(i)){
                    let v=properties::parse_yaml(lines[1..end].join("\n").as_bytes())?;
                    let typename=match v{Value::Object(_)=>"dict",Value::Array(_)=>"list",Value::Null=>"NoneType",Value::Bool(_)=>"bool",Value::Number(_)=>"number",Value::String(_)=>"str"};
                    audit.check("FRONTMATTER_MAPPING","line 1",json!("mapping"),json!(typename),Some(v.is_object()));
                }
            }
            audit.check("NOTE_STRUCTURE","candidate",json!(0),json!(findings.iter().filter(|f|f.level=="error").count()),None);
            for f in findings{
                if f.level=="error"{audit.check(f.code,&format!("line {}",f.line),json!("satisfies structural rule"),json!(f.message),Some(false));}
                else{let mut v=serde_json::to_value(f)?;v["status"]=json!("pending");audit.prompts.push(v);}
            }
            timings.insert("validate_note".into(),json!(started.elapsed().as_millis()));
            let started=std::time::Instant::now();
            for p in presentation::lint(&text)?{let mut v=serde_json::to_value(p)?;v["status"]=json!("pending");audit.prompts.push(v);}
            timings.insert("presentation".into(),json!(started.elapsed().as_millis()));
            let started=std::time::Instant::now();
            let inv=inventory::inspect(&text)?;
            timings.insert("inventory".into(),json!(started.elapsed().as_millis()));
            for f in &inv.grid_findings{audit.check(f.code,&f.identity,json!("valid Rich Table grid"),json!(f.message),Some(false));}
            for(kind,target,line)in &inv.targets{
                let hits=if *kind=="block"{usize::from(inv.anchors.contains_key(target))}else{*inv.headings.get(target).unwrap_or(&0)};
                audit.check("INTERNAL_TARGET",&format!("line {line}: {target}"),json!(1),json!(hits),None);
            }
            cache.0=Some(TextAnalysis{digest:cache_key,checks:audit.checks.clone(),prompts:audit.prompts.clone(),inventory:inv});
        }
        let inv=&cache.0.as_ref().expect("completed text analysis").inventory;
        for(line,hit) in &inv.section_mentions{
            audit.prompts.push(json!({"code":"SECTION_REFERENCE_REVIEW","status":"pending","line":line,"text":hit,
                "message":"核对是否确指本篇章节，外部文献指代保留原义。"}));
        }
        counts=inv.counts.clone();
        let external_started=std::time::Instant::now();
        let mut hashes=Map::new();
        if !contract.is_null()&&audit.shape(contract.is_object(),"contract","mapping"){
            audit.check("CONTRACT_FIELDS","contract",json!([]),extras(contract,FIELDS),None);
            audit.check("CONTRACT_VERSION","contract",json!(1),contract["schema_version"].clone(),Some(contract["schema_version"].as_u64()==Some(1)));
            let structure=contract.get("tex_structure");
            if let Some(binding)=structure {
                let mut source=crate::tex_source::bound_structure(binding,path.parent().unwrap_or(Path::new(".")))?;
                source["table_delivery"]=contract["table_delivery"].clone();
                let diagrams = match contract.get("diagram_context") {
                    Some(context) => crate::paper_item::verified_diagram_lines(context,binding,&source,&audit.root,raw,inv)?,
                    None => Default::default(),
                };
                let (checks,prompts)=crate::tex_source::check_structure_with_diagrams(&source,raw,inv,&diagrams);
                audit.checks.extend(checks);
                audit.checks.extend(crate::tex_source::section_checks(&source,rendering,&contract["section_delivery"],raw,inv));
                audit.prompts.extend(prompts);
            }
            let sources=if structure.is_some() && contract.get("sources").is_none(){Map::new()}else{audit.sources(&contract["sources"])};
            if let Some(v)=contract.get("plan_sha256"){audit.shape(digest(v),"plan_sha256","SHA-256");audit.shape(!rendering.is_null(),"rendering","mapping bound to plan digest");}
            audit.units(contract.get("required_units").unwrap_or(&json!([])),&sources,rendering,raw,contract,&inv);
            hashes=audit.expectations(contract,&inv);
            let has_expectation=["required_units","required_anchors","counts","table_dimensions","resources"].iter().any(|k|contract.get(*k).is_some_and(|v|match v{Value::Array(a)=>!a.is_empty(),Value::Object(m)=>!m.is_empty(),Value::Null=>false,_=>true}));
            if has_expectation{coverage="verified_against_contract";}
        }else if !rendering.is_null(){audit.check("UNBOUND_MAPPING","rendering",json!("source-bound required units"),json!("no contract"),Some(false));}
        for(href,line,syntax)in &inv.resources{audit.resource(href,*line,syntax,&hashes,false);}
        timings.insert("contract_and_resources".into(),json!(external_started.elapsed().as_millis()));
        Ok(())
    })();
    if let Err(e)=result{audit.check("INPUT_INVALID","candidate or supplied evidence",json!("readable supported data"),json!(e.to_string()),Some(false));}
    let failed=audit.checks.iter().any(|c|c["status"]=="fail");
    if !contract.is_null()&&failed{coverage="failed";}
    let binary=files::snapshot(&std::env::current_exe()?)?;
    let rules=hash(&json!({"engine":"rust","version":ENGINE_VERSION,"binary_sha256":binary["sha256"]}));
    fingerprints["resource_root"]=json!(audit.root.to_string_lossy());
    let evidence:Vec<_>=audit.checks.iter().filter(|v|v["code"].as_str().is_some_and(|s|s.starts_with("RESOURCE_")||s=="SOURCE_HASH"))
        .map(|v|json!([v["code"],v["location"],v["actual"]])).collect();
    fingerprints["file_evidence_sha256"]=json!(hash(&json!(evidence)));let input_hash=hash(&fingerprints);
    audit.prompts.push(json!({"code":"SOURCE_FIDELITY","status":"pending","message":"Compare meaning, translation, object identities and source inventory with originals."}));
    for item in audit.checks.iter_mut().chain(audit.prompts.iter_mut()){
        if item.get("stage").is_none(){item["stage"]=json!(stage(item["code"].as_str().unwrap_or("")));}
        item["input_sha256"]=json!(input_hash);item["rules_sha256"]=json!(rules);
    }
    Ok(json!({"schema_version":1,"mechanical_status":if failed{"fail"}else{"pass"},"source_coverage":coverage,
        "source_fidelity":"not_assessed","inputs":fingerprints,"input_sha256":input_hash,"rules_sha256":rules,
        "counts":counts,"checks":audit.checks,"review_prompts":audit.prompts}))
}

fn verify_source_presentation(text: &str, source_title: Option<&str>) -> Result<()> {
    let parts = properties::split(text.as_bytes())?;
    let lines = inventory::visible(text, false);
    let Some((index, title)) = lines.iter().enumerate().find_map(|(index, line)|
        validate::heading(line).filter(|(level, _)| *level == 1).map(|(_, title)| (index, title))
    ) else {
        ensure!(source_title.is_none(), "Source edition requires an original H1 title");
        return Ok(());
    };
    let is_han = |c: char| ('\u{3400}'..='\u{9fff}').contains(&c);
    let has_han = |value: &str| value.chars().any(is_han);
    if let Some(expected) = source_title {
        let unescaped = rx!(r"\\([[:punct:]])").replace_all(title, "$1");
        ensure!(unescaped.split_whitespace().eq(expected.split_whitespace()),
            "Source H1 differs from the confirmed original title");
    }
    let source_title = source_title.unwrap_or(title);
    if source_title.chars().filter(|c| c.is_ascii_alphabetic()).count()
        <= source_title.chars().filter(|&c| is_han(c)).count() {
        return Ok(());
    }
    let values = properties::parse_yaml(parts.payload.context("Missing source edition properties")?)?;
    let map = values.as_object().context("Source edition properties must be a mapping")?;
    let kind = values["type"].as_str().context("Source edition requires an English type")?;
    anyhow::ensure!(matches!(kind, "Journal Article" | "Conference Paper" | "Thesis" | "Preprint")
        && (values["year"].is_u64() || map.get("year").is_some_and(Value::is_null))
        && values["keywords"].as_array().is_some_and(|words|
            words.iter().all(|word| word.as_str().is_some_and(|word| !has_han(word))))
        && (kind != "Journal Article" || values["journal"].as_str().is_some_and(|name| !has_han(name)))
        && map.keys().all(|key| !has_han(key)),
        "Source edition requires English properties and keyword values");
    let has_author_mark = |line: &str| line.contains("mailto:") || line.contains(concat!("$", "{}^{"));
    let mut header = lines.iter().enumerate().skip(index + 1)
        .take_while(|(_, line)| validate::heading(line).is_none())
        .filter(|(_, line)| !line.trim().is_empty());
    if let Some((line_index, line)) = header.next() {
        let followed_by_author = header.next().is_some_and(|(_, next)| {
            has_author_mark(next) && !next.trim_start().starts_with(concat!("$", "{}^{"))
        });
        ensure!(!has_han(line) || has_author_mark(line) || line.trim_start().starts_with('>')
            || (line_index != index + 1 && !followed_by_author),
            "Source has an added Chinese title on line {}", line_index + 1);
    }
    for (index, line) in lines.iter().enumerate() {
        if let Some((_, label)) = validate::heading(line) {
            let label = label[validate::heading_number_prefix(label).len()..].trim();
            anyhow::ensure!(!matches!(label, "摘要" | "参考文献"),
                "Use the source heading on line {}", index + 1);
        }
        let line = line.trim_start();
        if rx!(r"^\*\*图[ \t]*[A-Za-z]*[0-9][A-Za-z0-9.\-]*[：:]\*\*").is_match(line) {
            anyhow::bail!("Use the source figure label on line {}", index + 1);
        }
    }
    Ok(())
}

#[test]
fn source_presentation_rejects_chinese_delivery_defaults() {
    let note = "---\ntype: Journal Article\nyear: 2026\nkeywords: [mountain waves]\njournal: Example\n---\n\n# Article\n\n## 1 Abstract\n\n## 2 References\n\n**Figure 1:** Description\n";
    assert!(verify_source_presentation(note, Some("Article")).is_ok());
    for (old, new) in [
        ("# Article\n", "# Article\n中文译名\n"),
        ("# Article\n", "# Article\n\n中文译名\n\n[Author](mailto:a@example.org)\n"),
        ("# Article\n", "# Article 中文译名\n"),
        ("mountain waves", "山岳波"),
        ("type: Journal Article", "类型: 期刊论文"),
        ("## 2 References", "## 2 参考文献"),
        ("**Figure 1:**", "**图1：**"),
    ] {
        assert!(verify_source_presentation(&note.replace(old, new), Some("Article")).is_err(), "{new}");
    }
    assert!(verify_source_presentation(&note.replace("# Article\n", "# Article\n\n王明\n\nInstitute\n"),
        Some("Article")).is_ok());
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    #[test]
    fn cached_text_rechecks_candidate_sources_and_resources() {
        let tmp=tempfile::tempdir().unwrap();
        let root=tmp.path();
        let note=root.join("note.md");
        let source=root.join("source.txt");
        let resource=root.join("figure.png");
        fs::write(&note,"---\na: 1\n---\n\n![[figure.png]]\n").unwrap();
        fs::write(&source,b"original").unwrap();
        fs::write(&resource,b"original").unwrap();
        let digest=files::digest(b"original");
        let contract=json!({"schema_version":1,"sources":{"main":{"path":"source.txt","sha256":digest}},"resources":{"figure.png":digest}});
        let mut cache=TextCache::default();
        let mut run=|| {
            let mut timings=Map::new();
            let result=accept_cached(&note,&contract,Some(root),&Value::Null,normalize::Options::default(),None,&mut cache,&mut timings).unwrap();
            (result,timings["text_cache_hit"].as_bool().unwrap())
        };
        let (first,hit)=run();
        assert!(!hit);
        assert_eq!(run(),(first.clone(),true));
        fs::write(resource,b"modified").unwrap();
        fs::write(source,b"changed").unwrap();
        let (changed,hit)=run();
        assert!(hit);
        assert_ne!(changed["input_sha256"],first["input_sha256"]);
        for code in ["SOURCE_HASH","RESOURCE_HASH"] {
            assert!(changed["checks"].as_array().unwrap().iter().any(|row|row["code"]==code && row["status"]=="fail"));
        }
        fs::write(&note,"changed note").unwrap();
        assert!(!run().1);
    }
}
