//! Read-only native vault publication preflight. Bind actual candidate,
//! resources, source and destination bytes before any transaction. Planning
//! is not user authorization, source fidelity or a completed vault write.
use anyhow::{ensure,Context,Result};
use serde_json::{json,Value};
use std::{collections::{BTreeMap,BTreeSet},path::{Path,PathBuf},fs,sync::OnceLock};
use crate::{check_ledger,files,inventory,path,path_text,properties,workflow};
const BOUNDARY:&str="Read-only placement and actual file precondition plan. No vault write or note sync was performed; resource ownership, independently observed source checks and final authorization remain separate.";
fn key(s:&str)->String{
    use unicode_normalization::UnicodeNormalization;
    use unicode_casefold::UnicodeCaseFold;
    s.nfc().collect::<String>().case_fold().collect::<String>().nfc().collect()
}
fn segment(s:&str)->Result<()>{
    ensure!(!s.is_empty()&&!matches!(s,"."|"..")&&!s.ends_with(['.',' '])&&!s.chars().any(|c|c.is_control()||"\\/:<>\"|?*".contains(c)),"Unsafe vault path segment");
    let stem=s.split('.').next().unwrap_or("").trim_end_matches(' ').to_ascii_uppercase();
    ensure!(!["CON","PRN","AUX","NUL","CONIN$","CONOUT$"].contains(&stem.as_str())&&
        !stem.strip_prefix("COM").or_else(||stem.strip_prefix("LPT")).is_some_and(|n|n.chars().count()==1&&"123456789¹²³".contains(n)),"Reserved Windows filename");
    Ok(())
}
fn relative(s:&str)->Result<PathBuf>{let mut p=PathBuf::new();for v in s.split('/'){segment(v)?;p.push(v);}Ok(p)}

fn embed_occurrences(text: &str, require_wiki: bool) -> Result<Vec<(String, usize)>> {
    let inventory = inventory::inspect(text)?;
    ensure!(inventory.unparsed_embeds.is_empty(),
        "Unsupported or malformed embeds at (line, column) {:?}; use explicit vault-relative embed paths", inventory.unparsed_embeds);
    inventory.resources.into_iter().map(|(href, line, syntax)| {
        ensure!(!require_wiki || syntax == "wiki",
            "Line {line}: paired notes require vault-root-relative wiki media embeds: {href}");
        let decoded = if syntax == "wiki" {
            ensure!(!href.contains(['^', '[', ']']) && !href.contains("%%"),
                "Unsupported wiki embed path at line {line}: {href}");
            href
        } else {
            ensure!(!href.contains(['#', '?']), "Embed contains fragment or query at line {line}: {href}");
            percent_encoding::percent_decode_str(&href).decode_utf8()
                .with_context(|| format!("Invalid embed encoding at line {line}: {href}"))?.into_owned()
        };
        relative(&decoded).with_context(|| format!("Invalid vault-relative embed at line {line}: {decoded}"))?;
        ensure!(!decoded.contains('#'), "Embed contains fragment at line {line}: {decoded}");
        Ok((decoded, line))
    }).collect()
}

fn group_embed_lines(occurrences: &[(String, usize)]) -> BTreeMap<String, Vec<usize>> {
    let mut embeds = BTreeMap::<String, Vec<usize>>::new();
    for (relative_path, line) in occurrences {
        embeds.entry(relative_path.clone()).or_default().push(*line);
    }
    embeds
}

fn verify_readback_embeds(root: &Path, assets: &Path, note: &Path, note_sha: &str,
    resources: &[Value], require_wiki: bool) -> Result<(Vec<Value>, Vec<String>)> {
    let (bytes, _) = bounded(note, note_sha)?;
    let occurrences = embed_occurrences(std::str::from_utf8(&bytes)?, require_wiki)?;
    let mut embeds = group_embed_lines(&occurrences);
    let mut verified = Vec::with_capacity(resources.len());
    for row in resources {
        let rel = row["relative_path"].as_str().context("Transaction resource path")?;
        let lines = embeds.remove(rel).with_context(|| format!("Transaction asset has no embed in {}: {rel}", note.display()))?;
        let dest = target(root, rel, false).with_context(|| format!("Resolve embed {rel} at lines {lines:?}"))?;
        ensure!(within(&dest, assets)?, "Embed {rel} at lines {lines:?} is outside the asset root");
        let sha = hash(&row["expected_sha256"])?;
        let record = verify_prior(&dest, Some(sha))
            .with_context(|| format!("Verify embed {rel} at lines {lines:?} in {}", note.display()))?
            .context("Published asset missing")?;
        ensure!(fs::metadata(&dest)?.len() > 0, "Empty embed {rel} at lines {lines:?}");
        verified.push(json!({"relative_path":rel, "path":record["path"], "lines":lines, "sha256":record["sha256"]}));
    }
    ensure!(embeds.is_empty(), "Actual embeds missing from transaction in {}: {embeds:?}", note.display());
    Ok((verified, occurrences.into_iter().map(|(path, _)| path).collect()))
}

fn resolved_entry(path:&Path)->Result<PathBuf>{
    ensure!(path.is_absolute()&&!path.components().any(|c|matches!(c,std::path::Component::ParentDir)),"Expected an absolute path without traversal");
    for ancestor in path.ancestors(){
        match fs::symlink_metadata(ancestor){
            Ok(m)=>{
                ensure!(!files::is_linked(ancestor,&m),"Linked path not permitted");
                let suffix=path.strip_prefix(ancestor)?;
                ensure!(suffix.as_os_str().is_empty()||m.is_dir(),"Expected directory ancestor");
                let actual=files::canonical(ancestor)?;
                return Ok(if suffix.as_os_str().is_empty(){actual}else{actual.join(suffix)});
            }
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>continue,
            Err(e)=>return Err(e.into())
        }
    }
    anyhow::bail!("Existing vault ancestor required")
}
pub(crate) fn directory_identity(path:&Path)->Result<PathBuf>{
    let actual=resolved_entry(path)?;
    #[cfg(windows)] {Ok(PathBuf::from(key(&path_text(&actual)?)))}
    #[cfg(not(windows))] {Ok(actual)}
}
fn within(path:&Path,root:&Path)->Result<bool>{Ok(directory_identity(path)?.starts_with(directory_identity(root)?))}
pub(crate) fn vault_relative_directory(vault:&Path,path:&Path)->Result<String>{
    let root=actual_root(vault)?;
    actual_root(&root.join(".obsidian"))?;
    ensure!(within(path,&root)?,"Directory is outside vault");
    let actual=resolved_entry(path)?;
    let rel:PathBuf=actual.components().skip(root.components().count()).collect();
    let rel=rel.to_str().context("Unicode relative directory required")?.replace('\\',"/");
    target(&root,&rel,true)?;
    Ok(rel)
}
pub(crate) fn actual_root(p:&Path)->Result<PathBuf>{
    let m=fs::symlink_metadata(p).with_context(||format!("Directory not found or inaccessible: {}",p.display()))?;
    ensure!(m.is_dir()&&!files::is_linked(p,&m),"Expected real directory: {}",p.display());
    files::canonical(p)
}
/// Check every existing parent, including case/normalization aliases, without
/// creating a directory. Future path components are explicit and portable.
pub(crate) fn target(root:&Path,raw:&str,directory:bool)->Result<PathBuf>{
    let r=relative(raw)?;let mut p=root.to_owned();let count=r.components().count();let mut missing=false;
    for (i,c) in r.components().enumerate(){
        let name=c.as_os_str().to_str().context("Non-Unicode target")?;
        if !missing{
            let wanted=key(name);
            for e in fs::read_dir(&p)?{
                let e=e?;let actual=e.file_name();let actual=actual.to_str().context("Non-Unicode sibling path")?;
                ensure!(key(actual)!=wanted||actual==name,"Case/Unicode path collision: {actual} vs {name}");
            }
        }
        p.push(name);
        match fs::symlink_metadata(&p){
            Ok(m)=>{
                ensure!(!files::is_linked(&p,&m)&&(if directory||i+1<count{m.is_dir()}else{m.is_file()}),"Unsafe linked or wrong-type vault target");
                ensure!(files::canonical(&p)?.starts_with(root),"Target escapes vault root");
            }
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>missing=true,
            Err(e)=>return Err(e.into())
        }
    }Ok(p)
}
fn record(p:&Path)->Result<Option<Value>>{
    match fs::symlink_metadata(p){
        Ok(m)=>{ensure!(!files::is_linked(p,&m)&&m.is_file(),"Unsafe existing target");Ok(Some(check_ledger::bind_file(p)?))},
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>Ok(None),
        Err(e)=>Err(e.into())
    }
}
fn reason(code:&str,path:&Path,message:&str)->Value{json!({"code":code,"path":path.to_string_lossy(),"message":message})}
fn sha(s:&str)->bool{s.len()==64&&s.bytes().all(|b|b.is_ascii_digit()||(b'a'..=b'f').contains(&b))}
pub struct Options<'a>{
    pub run:&'a Path,pub run_sha:&'a str,pub vault:&'a Path,pub literature_relative:&'a str,pub assets_relative:&'a str,
    pub note_relative:&'a str,pub expected_existing_sha:Option<&'a str>,pub inspect_workflow:bool,
}
pub fn plan(opt:Options<'_>,mut progress:impl FnMut(usize,usize,&str))->Result<Value>{
    ensure!(sha(opt.run_sha),"Actual workflow SHA-256 required");
    if let Some(h)=opt.expected_existing_sha{ensure!(sha(h),"Expected target SHA-256 must be an actual digest");}
    let (raw,run_binding)=files::read_bound(opt.run)?;
    ensure!(run_binding["sha256"]==opt.run_sha,"Workflow changed before placement planning");
    let run=crate::parse_json(std::str::from_utf8(&raw)?)?;
    ensure!(run["schema_version"].as_u64()==Some(1)&&run["workflow_profile"]=="complete_pdf_candidate_v1","Actual complete-workflow record required");
    let root=actual_root(opt.vault)?;
    ensure!(actual_root(&root.join(".obsidian"))?.starts_with(&root),"Confirm an actual vault root");
    let lit=target(&root,opt.literature_relative,true)?;
    ensure!(lit.is_dir(),"Confirmed literature directory must exist");
    let assets=target(&root,opt.assets_relative,true)?;
    ensure!(!within(&lit,&assets)?,"The note root cannot lie inside the shared asset directory");
    let note=target(&root,opt.note_relative,false)?;
    ensure!(within(&note,&lit)?&&!within(&note,&assets)?&&note.extension().is_some_and(|v|v=="md"),"Note target must be a Markdown file within the literature root, outside assets");
    let rp=path(&run_binding["path"])?;let base=rp.parent().context("Run directory")?;
    let work=actual_root(&base.join(path(&run["config"]["work_root"])?))?;
    let resource_root=actual_root(&base.join(path(&run["config"]["resource_root"])?))?;
    ensure!(!work.starts_with(&root)&&!resource_root.starts_with(&root)&&!rp.starts_with(&root),"Work, candidate resources and receipt must remain outside vault");
    let cp=files::canonical(&base.join(path(&run["config"]["candidate_path"])?))?;
    ensure!(!cp.starts_with(&root)&&cp!=note,"Candidate must be an independent library-external file");
    ensure!(fs::metadata(&cp)?.len()<=32*1024*1024,"Candidate exceeds preflight byte budget");
    let (raw,candidate)=files::read_bound(&cp)?;
    ensure!(raw.len()<=32*1024*1024,"Candidate exceeded preflight budget while reading");
    let text=std::str::from_utf8(&raw)?;
    let mut findings=Vec::new();
    if raw.contains(&b'\r'){findings.push(reason("CANDIDATE_NOT_LF",&cp,"Final note must preserve UTF-8 LF bytes."));}
    let properties=properties::split(&raw)?;
    if let Some(payload)=properties.payload{
        let yaml=properties::parse_yaml(payload)?;
        if !yaml.is_object()||yaml.get("库内参考文献").is_some(){findings.push(reason("CANDIDATE_PROPERTIES",&cp,"Resolve deprecated or malformed YAML before publication."));}
    }else{findings.push(reason("CANDIDATE_PROPERTIES",&cp,"Final candidate has no top-level property mapping."));}
    if run["naming"]["filename"].as_str()!=note.file_name().and_then(|s|s.to_str())||run["naming"]["status"]=="pending"{
        findings.push(reason("NAMING_PLAN_PENDING_OR_DIFFERENT",&note,"Complete the actual naming plan for this target."));
    }
    let existing=record(&note)?;
    match (&existing,opt.expected_existing_sha){
        (None,None)=>{},
        (Some(r),Some(h)) if r["sha256"]==h=>{},
        (actual,expected)=>findings.push(reason("TARGET_PRECONDITION_MISMATCH",&note,&format!(
            "Preserve the current target; expected {}, actual {}.",
            expected.unwrap_or("absent"),
            actual.as_ref().and_then(|v|v["sha256"].as_str()).unwrap_or("absent")
        ))),
    }
    let mut inputs=vec![candidate.clone(),run_binding.clone()];
    let mut sources=Vec::new();let mut identities=BTreeSet::new();
    for s in run["identity"]["sources"].as_array().filter(|a|!a.is_empty()).context("Retain actual workflow sources")?{
        let id=s["id"].as_str().filter(|s|!s.is_empty()).context("Source identity")?;
        ensure!(identities.insert(id),"Duplicate source ID");
        let b=check_ledger::bind_file(&base.join(path(&s["path"])?))?;
        ensure!(b["sha256"]==s["sha256"],"Workflow source changed");
        inputs.push(b.clone());sources.push(json!({"id":id,"file":b}));
    }
    let embeds=group_embed_lines(&embed_occurrences(text, false)?);
    let mut resource_rows=Vec::with_capacity(embeds.len());let n=embeds.len();
    for (i,(href,lines)) in embeds.into_iter().enumerate(){
        let dst=target(&root,&href,false)?;
        ensure!(within(&dst,&assets)?,"Embed outside declared vault asset directory");
        let src=target(&resource_root,&href,false)?;
        let source=record(&src)?.context("Actual candidate embed bytes missing")?;
        ensure!(fs::metadata(&src)?.len()>0,"Candidate embed is empty");
        inputs.push(source.clone());
        let prior=record(&dst)?;
        let disposition=if let Some(p)=&prior{
            if p["sha256"]!=source["sha256"]{
                findings.push(reason("ASSET_CONFLICT",&dst,"Different existing asset bytes; never overwrite. Choose a new planned path."));"conflict"
            }else{
                findings.push(reason("ASSET_OWNERSHIP_PENDING",&dst,"Equal bytes alone do not establish resource ownership; verify the existing owner."));"same_bytes_ownership_pending"
            }
        }else{"create_if_absent"};
        resource_rows.push(json!({"relative_path":href,"source":source,"destination":path_text(&dst)?,"existing":prior,
            "disposition":disposition,"candidate_lines":lines}));
        progress(i+1,n,"verify actual vault publication resources");
    }
    let inspection=if opt.inspect_workflow{Some(workflow::inspect(opt.run,&mut progress)?)}else{None};
    if inspection.as_ref().is_none_or(|r|r["records_ready"]!=true){
        findings.push(reason("WORKFLOW_NOT_READY",&rp,"Actual complete delivery inspection must pass before publication."));
    }
    if run["scope"]["write_vault"]!=true{findings.push(reason("VAULT_WRITE_NOT_AUTHORIZED",&rp,"Original run does not authorize vault writes."));}
    for input in &inputs{
        ensure!(check_ledger::bind_file(&path(&input["path"])?)?==*input,"Plan input changed while reading");
    }
    ensure!(record(&note)?==existing,"Note target changed during read-only planning");
    for r in &resource_rows{
        ensure!(record(&path(&r["destination"])?)?==r["existing"].as_object().map(|_|r["existing"].clone()),"Resource target changed during planning");
    }
    let ready=findings.is_empty();
    Ok(json!({"schema_version":1,"run":run_binding,"candidate":candidate,"vault_root":path_text(&root)?,
        "literature_root":path_text(&lit)?,"assets_root":path_text(&assets)?,"note_relative_path":opt.note_relative,
        "target_path":path_text(&note)?,"expected_existing_sha256":opt.expected_existing_sha,"existing":existing,
        "sources":sources,"resources":resource_rows,"findings":findings,"workflow_inspection":inspection,
        "preconditions_ready":ready,"vault_modified":false,"source_fidelity":"not_assessed",
        "backup_required":existing.is_some(),"boundary":BOUNDARY}))
}


// Independent Markdown file transaction. The full workflow gate remains
// mandatory for complete_workflow; standalone edits do not grant acceptance.
use std::io::{self,Write};
const TX_BOUNDARY:&str="Exact file write/readback. Native writers using the same user state directory coordinate by canonical vault identity. Rollback retains later edits and shared resources.";
const NOTE_LIMIT:u64=32*1024*1024;
const RESOURCE_LIMIT:u64=4*1024*1024*1024;
fn hash(v:&Value)->Result<&str>{v.as_str().filter(|s|sha(s)).context("Actual SHA-256 required")}
fn prior(v:&Value)->Result<Option<&str>>{if v.is_null(){Ok(None)}else{Ok(Some(hash(v)?))}}
fn verify_prior(p:&Path,h:Option<&str>)->Result<Option<Value>>{
    let current=record(p)?;
    let actual=current.as_ref().and_then(|b|b["sha256"].as_str());
    ensure!(actual==h,"TARGET_PRECONDITION_MISMATCH: {} (expected {}, actual {})",p.display(),h.unwrap_or("absent"),actual.unwrap_or("absent"));Ok(current)
}
fn bounded(p:&Path,h:&str)->Result<(Vec<u8>,Value)>{
    crate::check_write::no_link(p)?;
    ensure!(fs::metadata(p)?.len()<=NOTE_LIMIT,"File exceeds transaction input budget");
    let(raw,b)=files::read_bound(p)?;
    ensure!(raw.len() as u64<=NOTE_LIMIT&&b["sha256"]==h&&check_ledger::bind_file(p)?==b,"File changed while reading");
    Ok((raw,b))
}
fn new_bytes(p:&Path,raw:&[u8])->Result<Value>{
    ensure!(record(p)?.is_none(),"Keep existing evidence or target");
    let mut tmp=tempfile::NamedTempFile::new_in(p.parent().context("Output parent")?)?;
    tmp.write_all(raw)?;tmp.as_file().sync_all()?;
    tmp.persist_noclobber(p).map_err(|e|anyhow::anyhow!("Exclusive write failed: {}",e.error))?;
    let b=check_ledger::bind_file(p)?;ensure!(b["sha256"]==files::digest(raw),"Readback differs");Ok(b)
}
fn journal(p:&Path,v:&Value)->Result<Value>{
    let mut bytes=serde_json::to_vec_pretty(v)?;bytes.push(b'\n');new_bytes(p,&bytes)
}
fn parents(root:&Path,rel:&str)->Result<PathBuf>{
    let parts:Vec<_>=rel.split('/').collect();let mut prefix=String::new();
    for name in &parts[..parts.len().saturating_sub(1)]{
        if !prefix.is_empty(){prefix.push('/');}prefix.push_str(name);
        let p=target(root,&prefix,true)?;
        match fs::create_dir(&p){Ok(())=>{},Err(e) if e.kind()==io::ErrorKind::AlreadyExists=>{},Err(e)=>return Err(e.into())}
        ensure!(actual_root(&p)?.starts_with(root),"Parent escaped vault");
    }target(root,rel,false)
}
fn replace_note(p:&Path,old:&str,raw:&[u8])->Result<Value>{
    crate::check_write::no_link(p)?;
    let mut tmp=tempfile::NamedTempFile::new_in(p.parent().context("Note parent")?)?;
    tmp.write_all(raw)?;tmp.as_file().sync_all()?;fs::set_permissions(tmp.path(),fs::metadata(p)?.permissions())?;
    verify_prior(p,Some(old))?;
    tmp.persist(p).map_err(|e|anyhow::anyhow!("Atomic replacement failed: {}",e.error))?;
    let b=check_ledger::bind_file(p)?;ensure!(b["sha256"]==files::digest(raw),"Note readback differs");Ok(b)
}
fn copy_resource(src:&Path,h:&str,dst:&Path)->Result<Value>{
    crate::check_write::no_link(src)?;verify_prior(dst,None)?;
    let size=fs::metadata(src)?.len();ensure!(size>0&&size<=RESOURCE_LIMIT,"Resource exceeds budget or is empty");
    let mut tmp=tempfile::NamedTempFile::new_in(dst.parent().context("Asset parent")?)?;
    use std::io::Read;
    let n=io::copy(&mut fs::File::open(src)?.take(RESOURCE_LIMIT+1),&mut tmp)?;
    tmp.as_file().sync_all()?;
    ensure!(n==size&&files::snapshot(tmp.path())?["sha256"]==h&&check_ledger::bind_file(src)?["sha256"]==h,"Asset changed during copy");
    tmp.persist_noclobber(dst).map_err(|e|anyhow::anyhow!("Asset already exists or publication failed: {}",e.error))?;
    let b=check_ledger::bind_file(dst)?;ensure!(b["sha256"]==h,"Asset readback differs");Ok(b)
}
fn tx_lock(vault:&Path,backup:&Path)->Result<crate::check_write::TargetLock>{
    ensure!(!backup.starts_with(vault)&&!vault.starts_with(backup),"Use a separate existing backup root outside vault");
    #[cfg(not(test))]
    let state=crate::user_profile::state_root()?;
    #[cfg(test)]
    let state=tests::transaction_state_root()?;
    crate::pipeline::ensure_outside_vault(&state.join("publication.lock"))?;
    let directory=crate::check_write::ensure_state_path(&state)?;
    let id=files::digest(key(&path_text(&actual_root(vault)?)?).as_bytes());
    crate::check_write::lock_target(&directory.join(format!("publication-{id}")))
}
pub struct CommitOptions<'a>{
    pub vault:&'a Path,pub backup_root:&'a Path,pub literature_relative:&'a str,pub assets_relative:&'a str,
    pub note_relative:&'a str,pub candidate:&'a Path,pub candidate_sha:&'a str,pub expected_existing_sha:Option<&'a str>,
    pub resources:&'a Value,pub authorized:bool,pub scope:&'a str,pub workflow_run:Option<(&'a Path,&'a str)>,
}
pub fn commit(opt:CommitOptions<'_>,mut progress:impl FnMut(usize,usize,&str))->Result<Value>{
    ensure!(matches!(opt.scope,"standalone_markdown"|"complete_workflow"),"Edition publication requires the checked publisher");
    commit_with_source(opt,None,&mut progress)
}
fn commit_with_source(opt:CommitOptions<'_>,source:Option<&Value>,mut progress:impl FnMut(usize,usize,&str))->Result<Value>{
    ensure!(opt.authorized,"Explicit write authorization required");
    ensure!(matches!(opt.scope,"standalone_markdown"|"complete_workflow"|"source_note"|"translated_note")&&sha(opt.candidate_sha)&&opt.expected_existing_sha.is_none_or(sha),"Explicit scope and SHA-256 preconditions required");
    ensure!((opt.scope=="translated_note")==source.is_some(),"Translation requires the published source receipt");
    let root=actual_root(opt.vault)?;actual_root(&root.join(".obsidian"))?;
    let backup=actual_root(opt.backup_root)?;let _lock=tx_lock(&root,&backup)?;
    let lit=target(&root,opt.literature_relative,true)?;
    let assets=target(&root,opt.assets_relative,true)?;ensure!(!within(&lit,&assets)?,"The note root cannot lie inside the shared asset directory");
    if matches!(opt.scope,"source_note"|"translated_note"){
        ensure!(crate::user_profile::edition_root(&root,opt.scope)?==opt.literature_relative,"Publication must use the confirmed edition root");
    }
    let dst=target(&root,opt.note_relative,false)?;
    let verify_source=||->Result<()>{
        if let Some(binding)=source{
            let source=verify_source_publication(&root,binding)?;
            let published=path(&source["note"]["path"])?;
            let original_root=target(&root,source["literature_relative"].as_str().context("Original root")?,true)?;
            let a=directory_identity(&lit)?;let b=directory_identity(&original_root)?;
            ensure!(!a.starts_with(&b)&&!b.starts_with(&a),"Source and translation roots must be disjoint");
            ensure!(directory_identity(&published)?.strip_prefix(&b)?==directory_identity(&dst)?.strip_prefix(&a)?,"Translated collection path and filename must mirror the published source");
        }
        Ok(())
    };
    verify_source()?;
    ensure!(within(&dst,&lit)?&&!within(&dst,&assets)?&&dst.extension().is_some_and(|e|e=="md"),"Only scoped Markdown target");
    crate::check_write::no_link(opt.candidate)?;let cp=files::canonical(opt.candidate)?;
    ensure!(!cp.starts_with(&root),"Independent candidate outside vault required");
    let(raw,cb)=bounded(&cp,opt.candidate_sha)?;
    let text=std::str::from_utf8(&raw)?;
    ensure!(!raw.contains(&b'\r'),"Exact UTF-8 LF candidate required");
    let yaml=properties::parse_yaml(properties::split(&raw)?.payload.context("Beginning YAML required")?)?;
    ensure!(yaml.is_object()&&yaml.get("库内参考文献").is_none(),"Invalid or deprecated YAML");
    let findings=crate::validate::validate_note(text);
    ensure!(!findings.iter().any(|f|f.level=="error"),"Candidate has unresolved structure: {}",json!(findings));
    let before=verify_prior(&dst,opt.expected_existing_sha)?;
    let full=if opt.scope=="complete_workflow"{
        let(p,h)=opt.workflow_run.context("Original bound workflow required")?;
        let r=plan(Options{run:p,run_sha:h,vault:&root,literature_relative:opt.literature_relative,assets_relative:opt.assets_relative,
            note_relative:opt.note_relative,expected_existing_sha:opt.expected_existing_sha,inspect_workflow:true},&mut progress)?;
        ensure!(r["preconditions_ready"]==true&&r["candidate"]==cb,"Complete workflow is not ready");Some(r)
    }else{ensure!(opt.workflow_run.is_none(),"Standalone scope cannot claim full workflow");None};
    let require_wiki = matches!(opt.scope, "source_note" | "translated_note");
    let occurrences = embed_occurrences(text, require_wiki)?;
    let embeds = group_embed_lines(&occurrences);
    let mut rows=BTreeMap::<String,Value>::new();
    for r in opt.resources.as_array().filter(|a|a.len()<=4096).context("Explicit resource list required")?{
        let rel=r["relative_path"].as_str().context("Resource relative path")?;
        ensure!(embeds.contains_key(rel)&&!rows.contains_key(rel),"Resource must match one actual embed: {rel}");
        let dest=target(&root,rel,false)?;ensure!(within(&dest,&assets)?,"Resource outside asset root");
        let h=hash(&r["expected_source_sha256"])?;
        let expected=prior(r.get("expected_existing_sha256").context("Explicit prior hash or null")?)?;
        let current=verify_prior(&dest,expected)?;
        let source=if let Some(p)=r.get("source_path").filter(|v|!v.is_null()){
            let p=path(p)?;crate::check_write::no_link(&p)?;let p=files::canonical(&p)?;
            ensure!(!p.starts_with(&root),"New resource input must be outside vault");
            let b=check_ledger::bind_file(&p)?;ensure!(b["sha256"]==h,"Source asset changed");b
        }else{ensure!(current.is_some()&&expected==Some(h),"New asset requires source file");current.clone().unwrap()};
        if current.is_some(){ensure!(expected==Some(h)&&r["reuse_existing"]==true&&r["ownership_confirmed"]==true,"Never overwrite existing asset; reuse needs identical bytes and explicit ownership");}
        else{ensure!(r["reuse_existing"]!=true,"Cannot reuse missing asset");}
        ensure!(fs::metadata(path(&source["path"])?)?.len()>0,"Empty resource");
        rows.insert(rel.into(),json!({"relative_path":rel,"source":source,"expected_sha256":h,"before":current,"action":if expected.is_some(){"reuse"}else{"create"}}));
    }
    let missing: Vec<_> = embeds.iter().filter(|(rel, _)| !rows.contains_key(*rel)).collect();
    ensure!(missing.is_empty(),"Every actual embed needs explicit resource disposition: {missing:?}");
    if let Some(binding)=source{
        let published=verify_source_publication(&root,binding)?;
        let sequence = occurrences.iter().map(|(path, _)| path).collect::<Vec<_>>();
        ensure!(published["embed_sequence"] == json!(sequence),
            "Translated note media order or occurrence count differs from the published source");
        let resources=published["resources"].as_array().context("Source resource list")?;
        ensure!(resources.len()==rows.len(),"Translated note media differ from the published source");
        for asset in resources{
            let rel=asset["relative_path"].as_str().context("Source media path")?;
            ensure!(rows.get(rel).is_some_and(|row|row["expected_sha256"]==asset["expected_sha256"]&&row["action"]=="reuse"),
                "Translation must reuse published source media: {rel}");
        }
    }
    if let Some(r)=&full{
        let assets=r["resources"].as_array().context("Full workflow resources")?;ensure!(assets.len()==rows.len(),"Full resource coverage differs");
        for a in assets{let r=rows.get(a["relative_path"].as_str().context("Resource path")?).context("Unplanned asset")?;
            ensure!(a["source"]==r["source"]&&a["existing"]==r["before"],"Full resource binding differs");}
    }
    let tx=tempfile::Builder::new().prefix("z2o-write-").tempdir_in(&backup)?.keep();
    let old=if let Some(b)=&before{
        let(raw,actual)=bounded(&dst,hash(&b["sha256"])?)?;ensure!(actual==*b,"Prior note changed");
        Some(new_bytes(&tx.join("before.md"),&raw)?)
    }else{None};
    let new=new_bytes(&tx.join("candidate.md"),&raw)?;
    let plan=json!({"schema_version":1,"kind":"markdown_file_transaction","vault_root":path_text(&root)?,"backup_root":path_text(&backup)?,
        "scope":opt.scope,"source_publication":source,"note_relative":opt.note_relative,"literature_relative":opt.literature_relative,"assets_relative":opt.assets_relative,
        "before":before,"before_copy":old,"candidate":cb,"candidate_copy":new,"resources":rows.values().collect::<Vec<_>>(),
        "workflow_inspection":full,"boundary":TX_BOUNDARY});
    let pb=journal(&tx.join("transaction.json"),&plan)?;
    let mut created=vec![];let mut reused=vec![];
    let result=(||->Result<Value>{
        ensure!(check_ledger::bind_file(&cp)?==cb,"Candidate changed");
        for(i,(rel,r))in rows.iter().enumerate(){
            let dest=target(&root,rel,false)?;let h=hash(&r["expected_sha256"])?;
            verify_prior(&dest,r["before"]["sha256"].as_str())?;
            if r["action"]=="reuse"{reused.push(r["before"].clone());}
            else{
                journal(&tx.join(format!("asset-{i:04}-intent.json")),r)?;
                let b=copy_resource(&path(&r["source"]["path"])?,h,&parents(&root,rel)?)?;
                created.push(b.clone());journal(&tx.join(format!("asset-{i:04}-applied.json")),&b)?;
            }
            progress(i+1,rows.len()+1,"publish actual resource");
        }
        let resources = plan["resources"].as_array().context("Transaction resource list")?;
        for(rel,r)in &rows{verify_prior(&target(&root,rel,false)?,Some(hash(&r["expected_sha256"])?))?;}
        ensure!(check_ledger::bind_file(&cp)?==cb,"Candidate changed before note publication");
        verify_source()?;
        let dest=parents(&root,opt.note_relative)?;verify_prior(&dest,opt.expected_existing_sha)?;
        journal(&tx.join("note-intent.json"),&json!({"target":path_text(&dest)?,"sha256":opt.candidate_sha}))?;
        let after=if let Some(h)=opt.expected_existing_sha{replace_note(&dest,h,&raw)?}else{new_bytes(&dest,&raw)?};
        journal(&tx.join("note-applied.json"),&after)?;
        let readback=properties::audit_write(&cp,&dest)?;
        ensure!(readback["checks"]["WRITE-A04"]["status"]=="passed"&&readback["checks"]["WRITE-A05"]["status"]=="passed","Actual readback audit failed");
        let (verified_embeds, embed_sequence) = verify_readback_embeds(&root, &assets, &dest, opt.candidate_sha, resources, require_wiki)?;
        verify_source()?;
        progress(rows.len()+1,rows.len()+1,"read back actual note and assets");
        Ok(json!({"schema_version":1,"status":"verified_file_write","transaction":pb,"backup_directory":path_text(&tx)?,"note":after,
            "created_resources":created,"reused_resources":reused,"readback":readback,"verified_embeds":verified_embeds,"embed_sequence":embed_sequence,
            "obsidian_rendering":"not_assessed","scope":opt.scope,
            "full_workflow_accepted":false,"source_fidelity":"not_assessed","zotero_note_status":"not_requested","boundary":TX_BOUNDARY}))
    })();
    let(mut receipt,name)=match result{
        Ok(r)=>(r,"write-receipt.json"),
        Err(e)=>{
            let recovery=rollback_locked(&plan,&tx,&root).unwrap_or_else(|e|json!({"status":"recovery_blocked","reason":format!("{e:#}")}));
            (json!({"schema_version":1,"status":"partial_or_failed","transaction":pb,"backup_directory":path_text(&tx)?,"error":format!("{e:#}"),
                "created_resources":created,"recovery":recovery,"full_workflow_accepted":false,"source_fidelity":"not_assessed","boundary":TX_BOUNDARY}),"failed-receipt.json")
        }
    };
    let b=journal(&tx.join(name),&receipt)?;receipt["receipt"]=b;Ok(receipt)
}
fn rollback_locked(plan:&Value,tx:&Path,root:&Path)->Result<Value>{
    let rel=plan["note_relative"].as_str().context("Note relative path")?;
    let lit=target(root,plan["literature_relative"].as_str().context("Literature root")?,true)?;
    let assets=target(root,plan["assets_relative"].as_str().context("Asset root")?,true)?;
    ensure!(!within(&lit,&assets)?,"Invalid rollback asset scope");
    let dst=target(root,rel,false)?;
    if plan["scope"]=="translated_note"{
        let binding=&plan["source_publication"];
        let (bytes,_)=bounded(&path(&binding["path"])?,hash(&binding["sha256"])?)?;
        let receipt=crate::parse_json(std::str::from_utf8(&bytes)?)?;
        let tx=&receipt["transaction"];
        let (bytes,_)=bounded(&path(&tx["path"])?,hash(&tx["sha256"])?)?;
        let original=crate::parse_json(std::str::from_utf8(&bytes)?)?;
        ensure!(original["scope"]=="source_note"&&actual_root(&path(&original["vault_root"])?)?==root,"Invalid original publication scope");
        let source_root=target(root,original["literature_relative"].as_str().context("Source root")?,true)?;
        let source_note=target(root,original["note_relative"].as_str().context("Source note")?,false)?;
        let a=directory_identity(&source_root)?;let b=directory_identity(&lit)?;
        ensure!(!a.starts_with(&b)&&!b.starts_with(&a)&&directory_identity(&dst)?.strip_prefix(&b)?==directory_identity(&source_note)?.strip_prefix(&a)?,"Invalid paired rollback destination");
    }
    ensure!(within(&dst,&lit)?&&!within(&dst,&assets)?&&dst.extension().is_some_and(|e|e=="md"),"Invalid rollback scope");
    let before=plan["before"]["sha256"].as_str();let after=hash(&plan["candidate"]["sha256"])?;
    let current=record(&dst)?;let marker=tx.join("note-applied.json");
    let state=if current.as_ref().and_then(|b|b["sha256"].as_str())==before{"already_restored_or_not_written"}
    else if !marker.is_file(){"preserved_unconfirmed_write"}
    else{
        crate::check_write::no_link(&marker)?;ensure!(fs::metadata(&marker)?.len()<=NOTE_LIMIT,"Invalid marker");
        let applied=crate::pipeline::read_json(&marker)?;
        if applied["sha256"]!=after||applied["path"]!=path_text(&dst)?||current.as_ref()!=Some(&applied){"preserved_newer_or_unknown_note"}
        else if let Some(h)=before{
            let(raw,b)=bounded(&tx.join("before.md"),h)?;ensure!(b==plan["before_copy"],"Backup binding changed");
            replace_note(&dst,after,&raw)?;"restored_original"
        }else{
            let(raw,b)=bounded(&dst,after)?;ensure!(b==applied,"Created note changed");
            let saved=tx.join("removed-created-note.md");
            if saved.exists(){verify_prior(&saved,Some(after))?;}else{new_bytes(&saved,&raw)?;}
            verify_prior(&dst,Some(after))?;fs::remove_file(&dst)?;"removed_unchanged_created_note"
        }
    };
    let mut retained=vec![];
    for r in plan["resources"].as_array().context("Original resource list")?{
        let rel=r["relative_path"].as_str().context("Relative path")?;
        let p=target(root,rel,false)?;ensure!(within(&p,&assets)?,"Asset outside original scope");
        if let Some(b)=record(&p)?{retained.push(json!({"relative_path":rel,"file":b,"reason":"May be shared; never delete automatically"}));}
    }
    Ok(json!({"note_disposition":state,"current_note":record(&dst)?,"retained_resources":retained,
        "complete_resource_cleanup":false,"backup_directory":path_text(tx)?,"boundary":TX_BOUNDARY}))
}
pub fn rollback(p:&Path,h:&str,authorized:bool)->Result<Value>{
    ensure!(authorized,"Explicit rollback authorization required");
    let(raw,b)=bounded(p,h)?;let plan=crate::parse_json(std::str::from_utf8(&raw)?)?;
    ensure!(plan["schema_version"].as_u64()==Some(1)&&plan["kind"]=="markdown_file_transaction","Actual transaction required");
    let p=path(&b["path"])?;let tx=actual_root(p.parent().context("Transaction directory")?)?;
    ensure!(p==tx.join("transaction.json"),"Use original transaction plan");
    let root=actual_root(&path(&plan["vault_root"])?)?;
    let backup=actual_root(&path(&plan["backup_root"])?)?;
    ensure!(tx.parent()==Some(backup.as_path()),"Wrong external backup root");
    let _lock=tx_lock(&root,&backup)?;ensure!(check_ledger::bind_file(&p)?==b,"Plan changed");
    let mut r=rollback_locked(&plan,&tx,&root)?;r["transaction"]=b;
    let mut log=tempfile::Builder::new().prefix("rollback-").suffix(".json").tempfile_in(&tx)?;
    let mut raw=serde_json::to_vec_pretty(&r)?;raw.push(b'\n');log.write_all(&raw)?;log.as_file().sync_all()?;
    let(_,p)=log.keep().map_err(|e|anyhow::anyhow!("Cannot retain rollback receipt: {}",e.error))?;
    r["receipt"]=check_ledger::bind_file(&p)?;Ok(r)
}

pub struct StandalonePlanOptions<'a>{
    pub vault:&'a Path,
    pub literature_relative:&'a str,
    pub assets_relative:&'a str,
    pub note_relative:&'a str,
    pub candidate:&'a Path,
    pub resource_root:&'a Path,
    pub asset_source_dir:Option<&'a Path>,
    pub backup_root:Option<&'a Path>,
    pub expected_existing_sha:Option<&'a str>,
    pub reuse_identical_assets:bool,
    pub disambiguate_conflicts:bool,
    pub commit_request_output:Option<&'a Path>,
}

fn split_rel_asset(rel:&str)->(&str,&str,&str){
    let(dir_prefix,file)=match rel.rsplit_once('/'){
        Some((dir,f))=>( &rel[..dir.len()+1], f ),
        None=>("",rel),
    };
    let(stem,ext)=match file.rsplit_once('.'){
        Some((s,_)) if !s.is_empty()=>(s,&file[s.len()..]),
        _=> (file,""),
    };
    (dir_prefix,stem,ext)
}

fn choose_disambiguated_rel(
    root:&Path,assets:&Path,rr:&Path,old_rel:&str,src_sha:&str,used:&BTreeSet<String>
)->Result<(String,PathBuf,PathBuf)>{
    let(dir_prefix,stem,ext)=split_rel_asset(old_rel);
    let mut attempts=vec![
        format!("{dir_prefix}{stem}-{}{ext}",&src_sha[..8.min(src_sha.len())]),
        format!("{dir_prefix}{stem}-{}{ext}",&src_sha[..12.min(src_sha.len())]),
    ];
    for idx in 2..=99{
        attempts.push(format!("{dir_prefix}{stem}-{}-{idx}{ext}",&src_sha[..8.min(src_sha.len())]));
    }
    for cand in attempts{
        if used.contains(&cand){continue;}
        let Ok(dst)=target(root,&cand,false) else {continue;};
        if !within(&dst,assets)?{continue;}
        let dst_ok=match record(&dst)?{
            None=>true,
            Some(b)=>b["sha256"].as_str()==Some(src_sha),
        };
        if !dst_ok{continue;}
        let Ok(src_dst)=target(rr,&cand,false) else {continue;};
        let src_ok=match record(&src_dst)?{
            None=>true,
            Some(b)=>b["sha256"].as_str()==Some(src_sha),
        };
        if src_ok{return Ok((cand,dst,src_dst));}
    }
    anyhow::bail!("Unable to find a non-conflicting asset path for {old_rel}")
}

fn rewrite_embed_links(text:&str,rewrites:&BTreeMap<String,String>)->Result<String>{
    static WIKI_IMG:OnceLock<regex::Regex>=OnceLock::new();
    let wiki_img=WIKI_IMG.get_or_init(||regex::Regex::new(r"!\[\[([^\]\n|]+)(?:\|[^\]\n]*)?\]\]").expect("wiki image regex"));
    let mut out_lines=Vec::new();
    let mut fenced:Option<(u8,usize,String)>=None;
    let mut comment=None;
    let mut front=text.split('\n').next().is_some_and(|s|s.trim()=="---");
    for(index,orig_line)in text.split('\n').enumerate(){
        if front{
            out_lines.push(orig_line.to_owned());
            if index>0&&matches!(orig_line.trim(),"---"|"..."){front=false;}
            continue;
        }
        if let Some((mark,width,lang))=&fenced{
            let closing=crate::validate::closing(orig_line,*mark,*width);
            let keep_rich=lang=="rich-table";
            if closing{fenced=None;}
            if !keep_rich{out_lines.push(orig_line.to_owned());continue;}
        }else{
            let(masked,next)=crate::validate::mask_comments(orig_line,comment);
            if let Some((mark,width,lang))=crate::validate::fence(&masked){
                fenced=Some((mark,width,lang.into()));comment=next;
                out_lines.push(orig_line.to_owned());continue;
            }
            if crate::validate::indentation(&masked)>=4{
                comment=next;out_lines.push(orig_line.to_owned());continue;
            }
        }
        let(masked,next)=crate::validate::mask_comments(orig_line,comment);
        comment=next;
        let vis=crate::validate::mask_delimited(&crate::validate::mask_delimited(&masked,'\x60'),'$');
        let orig_off=crate::syntax::Offsets::new(orig_line);
        let vis_off=crate::syntax::Offsets::new(&vis);
        let mut edits:Vec<(usize,usize,String)>=Vec::new();
        for link in crate::syntax::scan_links(&vis){
            if !link.image{continue;}
            let decoded=percent_encoding::percent_decode_str(&link.href).decode_utf8()?.into_owned();
            if let Some(new_rel)=rewrites.get(&decoded){
                if let Some((ds,de,angle))=crate::syntax::link_destination_span(&vis,&link){
                    let oa=orig_off.remap(&vis_off,ds);
                    let ob=orig_off.remap(&vis_off,de);
                    let encoded=new_rel.replace('%', "%25");
                    let encoded=if !angle{encoded.replace(' ',"%20")}else{encoded};
                    edits.push((oa,ob,encoded));
                }
            }
        }
        for cap in wiki_img.captures_iter(&vis){
            if crate::syntax::escaped(&vis,cap.get(0).unwrap().start()){continue;}
            let m=cap.get(1).unwrap();
            if let Some(new_rel)=rewrites.get(m.as_str()){
                let oa=orig_off.remap(&vis_off,m.start());
                let ob=orig_off.remap(&vis_off,m.end());
                edits.push((oa,ob,new_rel.clone()));
            }
        }
        if edits.is_empty(){
            out_lines.push(orig_line.to_owned());
        }else{
            edits.sort_by_key(|e|e.0);
            let mut rebuilt=String::with_capacity(orig_line.len()+64);
            let mut cursor=0usize;
            for(a,b,rep)in edits{
                if a<cursor{continue;}
                rebuilt.push_str(&orig_line[cursor..a]);
                rebuilt.push_str(&rep);
                cursor=b;
            }
            rebuilt.push_str(&orig_line[cursor..]);
            out_lines.push(rebuilt);
        }
    }
    Ok(out_lines.join("\n"))
}

pub fn plan_standalone(opt:StandalonePlanOptions<'_>,mut progress:impl FnMut(usize,usize,&str))->Result<Value>{
    plan_edition(opt,None,None,&mut progress)
}
fn plan_edition(opt:StandalonePlanOptions<'_>,source:Option<&Value>,expected_media:Option<&Value>,mut progress:impl FnMut(usize,usize,&str))->Result<Value>{
    if let Some(h)=opt.expected_existing_sha{ensure!(sha(h),"Expected target SHA-256 must be an actual digest");}
    let root=actual_root(opt.vault).with_context(||format!("Invalid vault_root {}",opt.vault.display()))?;
    ensure!(actual_root(&root.join(".obsidian"))?.starts_with(&root),"Confirm an actual vault root");
    let lit=target(&root,opt.literature_relative,true)?;
    let assets=target(&root,opt.assets_relative,true)?;
    ensure!(!within(&lit,&assets)?,"The note root cannot lie inside the shared asset directory: {}",assets.display());
    let note=target(&root,opt.note_relative,false)?;
    ensure!(within(&note,&lit)?&&!within(&note,&assets)?&&note.extension().is_some_and(|v|v=="md"),
        "Note target must be a Markdown file within the literature root, outside assets");
    let backup=opt.backup_root.map(|b|->Result<PathBuf>{
        crate::pipeline::ensure_outside_vault(&b.join("probe"))?;
        if !b.exists(){fs::create_dir_all(b).with_context(||format!("Create backup_root {}",b.display()))?;}
        let b=actual_root(b)?;
        ensure!(!b.starts_with(&root)&&!root.starts_with(&b),"Backup root must lie outside vault: {}",b.display());
        Ok(b)
    }).transpose()?;
    crate::check_write::no_link(opt.candidate)?;
    let cp=files::canonical(opt.candidate).with_context(||format!("Invalid candidate_path {}",opt.candidate.display()))?;
    ensure!(!cp.starts_with(&root)&&cp!=note,"Candidate must be an independent vault-external file: {}",cp.display());
    let rr=if source.is_some(){root.clone()}else{actual_root(opt.resource_root)?};
    ensure!(source.is_some()||!rr.starts_with(&root),"Resource staging root must remain outside vault");
    let flat_asset_dir=opt.asset_source_dir.filter(|_|source.is_none()).map(|d|->Result<PathBuf>{
        let d=actual_root(d).with_context(||format!("Invalid asset_source_dir {}",d.display()))?;
        ensure!(!d.starts_with(&root)&&!root.starts_with(&d),"asset_source_dir must remain outside vault: {}",d.display());
        Ok(d)
    }).transpose()?;
    if let Some(out)=opt.commit_request_output{
        crate::pipeline::ensure_outside_vault(out)?;
        ensure!(!out.starts_with(&root),"Commit request output must remain outside vault");
    }
    ensure!(fs::metadata(&cp)?.len()<=NOTE_LIMIT,"Candidate exceeds byte budget");
    let(raw,mut candidate)=files::read_bound(&cp)?;
    ensure!(raw.len() as u64<=NOTE_LIMIT,"Candidate exceeded budget while reading");
    let text=std::str::from_utf8(&raw)?.to_owned();
    let mut findings=Vec::new();
    let has_crlf=raw.contains(&b'\r');
    if has_crlf{findings.push(reason("CANDIDATE_NOT_LF",&cp,"Final note must preserve UTF-8 LF bytes."));}
    let props=properties::split(&raw)?;
    if let Some(payload)=props.payload{
        let yaml=properties::parse_yaml(payload)?;
        if !yaml.is_object()||yaml.get("库内参考文献").is_some(){
            findings.push(reason("CANDIDATE_PROPERTIES",&cp,"Resolve deprecated or malformed YAML before publication."));
        }
    }else{
        findings.push(reason("CANDIDATE_PROPERTIES",&cp,"Final candidate has no top-level property mapping."));
    }
    let val_findings=crate::validate::validate_note(&text);
    for f in val_findings.iter().filter(|f|f.level=="error"){
        findings.push(reason("CANDIDATE_VALIDATION_ERROR",&cp,&format!("line {}: {} ({})",f.line,f.code,f.message)));
    }
    let existing=record(&note)?;
    match (&existing,opt.expected_existing_sha){
        (None,None)=>{},
        (Some(r),Some(h)) if r["sha256"]==h=>{},
        (actual,expected)=>findings.push(reason("TARGET_PRECONDITION_MISMATCH",&note,&format!(
            "Preserve the current target; expected {}, actual {}.",
            expected.unwrap_or("absent"),
            actual.as_ref().and_then(|v|v["sha256"].as_str()).unwrap_or("absent")
        ))),
    }
    let embeds=group_embed_lines(&embed_occurrences(&text,source.is_some())?);
    let expected_media = expected_media
        .map(|media| media.as_object().context("Expected media must be a map of paths to SHA-256"))
        .transpose()?;
    let can_rewrite=source.is_none()&&!has_crlf&&findings.is_empty();
    let mut used_rels:BTreeSet<String>=embeds.keys().cloned().collect();
    let mut rewrites=BTreeMap::<String,String>::new();
    let mut rewritten_assets=Vec::new();
    let mut resource_rows=Vec::with_capacity(embeds.len());
    let mut commit_resources=Vec::with_capacity(embeds.len());
    let n=embeds.len();
    for(i,(href,lines))in embeds.into_iter().enumerate(){
        let dst=target(&root,&href,false)?;
        ensure!(within(&dst,&assets)?,"Embed outside declared vault asset directory");
        let src=target(&rr,&href,false)?;
        if let Some(published)=source{
            let row=published["resources"].as_array().context("Source resource list")?.iter()
                .find(|r|r["relative_path"]==href).context("Embed absent from published source")?;
            verify_prior(&dst,Some(hash(&row["expected_sha256"])?) )?;
        }
        let (source,src_actual)=match record(&src)?{
            Some(s)=>(s,src.clone()),
            None=>{
                if let Some(ref flat)=flat_asset_dir{
                    let fname=Path::new(&href).file_name().and_then(|s|s.to_str()).context("Asset file name")?;
                    let cand_flat=flat.join(fname);
                    let rec=record(&cand_flat)?.with_context(||format!("Actual candidate embed bytes missing at {} or {}",src.display(),cand_flat.display()))?;
                    ensure!(files::canonical(&cand_flat)?.starts_with(flat),"Flat asset escaped asset_source_dir");
                    (rec,cand_flat)
                }else{
                    anyhow::bail!("Actual candidate embed bytes missing: {}",src.display());
                }
            }
        };
        ensure!(fs::metadata(&src_actual)?.len()>0,"Candidate embed is empty");
        let src_sha=source["sha256"].as_str().context("source sha256")?.to_owned();
        if let Some(expected) = expected_media.and_then(|hashes| hashes.get(&href)) {
            ensure!(expected.as_str() == Some(src_sha.as_str()), "Staged media changed: {href}");
        }
        let prior=record(&dst)?;
        let mut final_rel=href.clone();
        let mut final_dst=dst.clone();
        let mut final_src=source.clone();
        let mut final_prior=prior.clone();
        let mut reuse_existing=false;
        let mut ownership_confirmed=false;
        let disposition=if prior.is_none(){
            "create_if_absent"
        }else if prior.as_ref().is_some_and(|p|p["sha256"]==src_sha){
            if opt.reuse_identical_assets{
                reuse_existing=true;ownership_confirmed=true;"reuse_identical"
            }else{
                findings.push(reason("ASSET_OWNERSHIP_PENDING",&dst,"Equal bytes alone do not establish resource ownership; verify the existing owner."));
                "same_bytes_ownership_pending"
            }
        }else if opt.disambiguate_conflicts&&can_rewrite{
            let(new_rel,new_dst,new_rr_dst)=choose_disambiguated_rel(&root,&assets,&rr,&href,&src_sha,&used_rels)?;
            used_rels.insert(new_rel.clone());
            let src_file_path=path(&source["path"])?;
            let new_src_binding=if let Some(existing_rr)=record(&new_rr_dst)?{
                existing_rr
            }else{
                let created_rr=parents(&rr,&new_rel)?;
                copy_resource(&src_file_path,&src_sha,&created_rr)?
            };
            let new_dst_prior=record(&new_dst)?;
            if new_dst_prior.is_some(){
                if opt.reuse_identical_assets{
                    reuse_existing=true;ownership_confirmed=true;
                }else{
                    findings.push(reason("ASSET_OWNERSHIP_PENDING",&new_dst,"Disambiguated destination exists with identical bytes; verify ownership."));
                }
            }
            rewrites.insert(href.clone(),new_rel.clone());
            rewritten_assets.push(json!({"from":href,"to":new_rel,"sha256":src_sha}));
            final_rel=new_rel;
            final_dst=new_dst;
            final_src=new_src_binding;
            final_prior=new_dst_prior;
            "disambiguated_conflict"
        }else{
            findings.push(reason("ASSET_CONFLICT",&dst,"Different existing asset bytes; never overwrite. Choose a new planned path."));
            "conflict"
        };
        resource_rows.push(json!({
            "relative_path":final_rel,
            "original_relative_path":if final_rel!=href{json!(href)}else{Value::Null},
            "source":final_src,
            "destination":path_text(&final_dst)?,
            "existing":final_prior,
            "disposition":disposition,
            "candidate_lines":lines
        }));
        commit_resources.push(json!({
            "relative_path":final_rel,
            "source_path":if source.is_object()&&src_actual==dst{Value::Null}else{final_src["path"].clone()},
            "expected_source_sha256":src_sha,
            "expected_existing_sha256":final_prior.as_ref().map(|p|p["sha256"].clone()).unwrap_or(Value::Null),
            "reuse_existing":reuse_existing,
            "ownership_confirmed":ownership_confirmed
        }));
        progress(i+1,n,"plan standalone vault publication resources");
    }
    if findings.is_empty() && !rewrites.is_empty(){
        let rewritten_text=rewrite_embed_links(&text,&rewrites)?;
        for(path,_)in embed_occurrences(&rewritten_text, false)?{
            ensure!(!rewrites.contains_key(&path),"Failed to rewrite all instances of conflicting asset {path}");
        }
        // An immutable pipeline output may also be supplied directly as the candidate.
        let staged=rr.join(format!("z2o-rewritten-{}.md",files::digest(rewritten_text.as_bytes())));
        crate::pipeline::publish(&staged,rewritten_text.as_bytes())?;
        candidate=check_ledger::bind_file(&staged)?;
    }
    ensure!(record(&note)?==existing,"Note target changed during read-only planning");
    let mut commit_kwargs=serde_json::Map::new();
    if let Some(b)=&backup{commit_kwargs.insert("backup_root".into(),json!(path_text(b)?));}
    commit_kwargs.insert("literature_relative".into(),json!(opt.literature_relative));
    commit_kwargs.insert("assets_relative".into(),json!(opt.assets_relative));
    commit_kwargs.insert("note_relative".into(),json!(opt.note_relative));
    commit_kwargs.insert("candidate_path".into(),candidate["path"].clone());
    commit_kwargs.insert("expected_candidate_sha256".into(),candidate["sha256"].clone());
    commit_kwargs.insert("expected_existing_sha256".into(),existing.as_ref().map(|v|v["sha256"].clone()).unwrap_or(Value::Null));
    commit_kwargs.insert("resources".into(),Value::Array(commit_resources));
    commit_kwargs.insert("scope".into(),json!("standalone_markdown"));
    commit_kwargs.insert("authorized".into(),json!(false));
    let commit_request=json!({
        "schema_version":1,
        "operation":"vault_publish.commit_markdown",
        "args":[path_text(&root)?],
        "kwargs":Value::Object(commit_kwargs),
    });
    let mut commit_request_file=Value::Null;
    if let Some(out)=opt.commit_request_output{
        if let Some(parent)=out.parent().filter(|p|!p.as_os_str().is_empty()){fs::create_dir_all(parent)?;}
        let mut raw_req=serde_json::to_vec_pretty(&commit_request)?;
        raw_req.push(b'\n');
        crate::pipeline::publish_replace(out,&raw_req)?;
        commit_request_file=json!(path_text(&files::canonical(out)?)?);
    }
    let ready=findings.is_empty();
    Ok(json!({
        "schema_version":1,
        "scope":"standalone_markdown",
        "candidate":candidate,
        "candidate_rewritten":ready&&!rewrites.is_empty(),
        "rewritten_assets":rewritten_assets,
        "vault_root":path_text(&root)?,
        "literature_root":path_text(&lit)?,
        "assets_root":path_text(&assets)?,
        "note_relative_path":opt.note_relative,
        "target_path":path_text(&note)?,
        "expected_existing_sha256":opt.expected_existing_sha,
        "existing":existing,
        "resources":resource_rows,
        "findings":findings,
        "preconditions_ready":ready,
        "vault_modified":false,
        "source_fidelity":"not_assessed",
        "backup_required":existing.is_some(),
        "commit_request":commit_request,
        "commit_request_file":commit_request_file,
        "boundary":BOUNDARY
    }))
}

pub struct PublishStandaloneOptions<'a>{
    pub vault:&'a Path,
    pub backup_root:&'a Path,
    pub literature_relative:&'a str,
    pub assets_relative:&'a str,
    pub note_relative:&'a str,
    pub candidate:&'a Path,
    pub resource_root:&'a Path,
    pub asset_source_dir:Option<&'a Path>,
    pub expected_existing_sha:Option<&'a str>,
    pub reuse_identical_assets:bool,
    pub disambiguate_conflicts:bool,
    pub authorized:bool,
    pub report_output:Option<&'a Path>,
}

pub(crate) fn verify_acceptance(receipt:&Path,candidate_sha:&str)->Result<Value>{
    let result=crate::pipeline::read_json(receipt)?;
    let directory=receipt.parent().context("pipeline receipt directory")?;
    let acceptance=fs::read(directory.join("acceptance.json"))?;
    ensure!(result["outputs"]["acceptance.json"]["sha256"]==files::digest(&acceptance),"Acceptance evidence differs from pipeline receipt");
    let audit:Value=serde_json::from_slice(&acceptance)?;
    ensure!(audit["mechanical_status"]=="pass","Candidate failed mechanical acceptance");
    ensure!(result["outputs"]["normalized.md"]["sha256"]==candidate_sha && audit["inputs"]["candidate_sha256"]==candidate_sha,
        "Planned note differs from accepted candidate; run the note pipeline on the final candidate before publishing");
    Ok(json!({"pipeline_status":result["status"],"mechanical_status":audit["mechanical_status"],
        "source_coverage":audit["source_coverage"],"source_fidelity":audit["source_fidelity"],
        "review_prompts_total":audit["review_prompts"].as_array().map(Vec::len)}))
}
pub fn publish_standalone(opt:PublishStandaloneOptions<'_>,progress:impl FnMut(usize,usize,&str))->Result<Value>{
    publish_standalone_checked(opt,None,progress)
}
pub(crate) fn verify_source_publication(vault:&Path,binding:&Value)->Result<Value>{
    verify_edition_publication(vault, binding, "source_note", None)
}

fn verify_edition_publication(vault: &Path, binding: &Value, role: &str, source: Option<&Value>) -> Result<Value> {
    let root=actual_root(vault)?;
    let receipt=path(&binding["path"])?;
    let (bytes,_)=bounded(&receipt,hash(&binding["sha256"])?)?;
    let result=crate::parse_json(std::str::from_utf8(&bytes)?)?;
    ensure!(result["scope"]==role&&result["status"]=="verified_file_write","Expected a verified {role} publication receipt");
    let tx=&result["transaction"];
    let (bytes,_)=bounded(&path(&tx["path"])?,hash(&tx["sha256"])?)?;
    let plan=crate::parse_json(std::str::from_utf8(&bytes)?)?;
    ensure!(plan["scope"]==role&&actual_root(&path(&plan["vault_root"])?)?==root,"Source receipt belongs to a different vault or role");
    if let Some(source) = source {
        ensure!(&plan["source_publication"] == source, "Translation receipt belongs to a different source publication");
    }
    let note=target(&root,plan["note_relative"].as_str().context("Source note relative path")?,false)?;
    ensure!(record(&note)?.as_ref()==Some(&result["note"])&&result["note"]["sha256"]==plan["candidate"]["sha256"],"Published source note changed");
    let assets=target(&root,plan["assets_relative"].as_str().context("Source media root")?,true)?;
    let literature=target(&root,plan["literature_relative"].as_str().context("Source note root")?,true)?;
    ensure!(within(&note,&literature)?&&!within(&note,&assets)?&&!directory_identity(&literature)?.starts_with(directory_identity(&assets)?),"Original source note outside its publication scope");
    let resources=plan["resources"].as_array().context("Source resource list")?;
    let (verified_embeds, embed_sequence) = verify_readback_embeds(&root, &assets, &note, hash(&result["note"]["sha256"])?, resources, true)?;
    let snapshot=&plan["candidate_copy"];
    ensure!(snapshot["sha256"]==result["note"]["sha256"],"Published source snapshot differs from the note");
    bounded(&path(&snapshot["path"])?,hash(&snapshot["sha256"])?)?;
    Ok(json!({"status":"source_published","note":result["note"],"literature_relative":plan["literature_relative"],"translation_input":snapshot,"receipt":binding,"resources":resources,"verified_embeds":verified_embeds,"embed_sequence":embed_sequence}))
}
pub(crate) fn start_translation(vault: &Path, binding: &Value) -> Result<Value> {
    let mut verified = verify_source_publication(vault, binding)?;
    let snapshot = &verified["translation_input"];
    let input = path(&snapshot["path"])?;
    let (bytes, _) = bounded(&input, hash(&snapshot["sha256"])?)?;
    let template = crate::translation_math::protect(std::str::from_utf8(&bytes)?)?;
    let filename = format!("translation-math-{}.md", files::digest(template.text.as_bytes()));
    let destination = input.parent().context("Source snapshot has no directory")?.join(filename);
    crate::pipeline::ensure_outside_vault(&destination)?;
    crate::pipeline::publish(&destination, template.text.as_bytes())?;
    verified["protected_translation_input"] = check_ledger::bind_file(&destination)?;
    Ok(verified)
}

pub(crate) fn bound_translation_source(binding: &Value) -> Result<String> {
    let (receipt, _) = bounded(&path(&binding["path"])?, hash(&binding["sha256"])?)?;
    let receipt = crate::parse_json(std::str::from_utf8(&receipt)?)?;
    let transaction = &receipt["transaction"];
    let (plan, _) = bounded(&path(&transaction["path"])?, hash(&transaction["sha256"])?)?;
    let plan = crate::parse_json(std::str::from_utf8(&plan)?)?;
    let vault = path(&plan["vault_root"])?;
    let verified = verify_source_publication(&vault, binding)?;
    let snapshot = &verified["translation_input"];
    let (bytes, _) = bounded(&path(&snapshot["path"])?, hash(&snapshot["sha256"])?)?;
    Ok(String::from_utf8(bytes)?)
}

fn paper_title(note: &str) -> Result<(String, Option<String>)> {
    let lines = crate::inventory::visible(note, false);
    let mut headings = lines.iter().enumerate().filter_map(|(index, line)| {
        crate::validate::heading(line).filter(|(level, _)| *level == 1)
            .map(|(_, title)| (index, title))
    });
    let (index, title) = headings.next().context("Paper requires an original H1 title")?;
    ensure!(headings.next().is_none(), "Paper must have exactly one H1 title");
    let escape = regex::Regex::new(r"\\([[:punct:]])")?;
    let title = escape.replace_all(title, "$1").split_whitespace().collect::<Vec<_>>().join(" ");
    let next = lines.get(index + 1).map(|line| line.trim()).filter(|line| !line.is_empty());
    Ok((title, next.map(str::to_owned)))
}

pub(crate) fn has_han(text: &str) -> bool {
    text.chars().any(|c| matches!(c, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' |
        '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{323af}'))
}

pub(crate) fn needs_chinese_translation(text: &str) -> bool {
    // Latin technical terms in Chinese text do not change its language.
    !has_han(text) || text.chars().any(|c| matches!(c, '\u{3040}'..='\u{30ff}' | '\u{ac00}'..='\u{d7af}'))
}

pub(crate) fn verify_translation_title(original: &str, translated: &str) -> Result<()> {
    let (source_title, _) = paper_title(original)?;
    let (actual_title, subtitle) = paper_title(translated)?;
    ensure!(actual_title == source_title, "Translated H1 must match the original title: {source_title}");
    if needs_chinese_translation(&source_title) {
        let subtitle = subtitle.context("Chinese translated title must immediately follow the original H1")?;
        let plain = crate::validate::mask_delimited(&subtitle, '$');
        ensure!(crate::validate::heading(&subtitle).is_none()
            && !subtitle.starts_with(['#', '>', '|', '<'])
            && crate::syntax::scan_links(&subtitle).is_empty()
            && has_han(&plain) && subtitle != source_title,
            "Expected a Chinese translated title immediately after the original H1");
    } else {
        ensure!(subtitle.is_none(), "A Chinese source H1 must be followed by a blank line");
    }
    Ok(())
}

#[test]
fn translated_title_preserves_original_h1_and_checks_chinese_subtitle() {
    let original = "# Persistent Mayer Path Homology\n\nAn Author\n";
    assert!(verify_translation_title(original, "# Persistent Mayer Path Homology\n持续Mayer路径同调\n\nAn Author\n").is_ok());
    for candidate in [
        "# 持续Mayer路径同调\n\nAn Author\n",
        "# Persistent Mayer Path Homology\n\nAn Author\n",
        "# Persistent Mayer Path Homology\nEnglish only\n\nAn Author\n",
        "# Persistent Mayer Path Homology\n## 持续Mayer路径同调\n",
    ] {
        assert!(verify_translation_title(original, candidate).is_err(), "{candidate}");
    }
    let chinese = "# 基于Mayer同调的结果\n\n王明\n";
    assert!(verify_translation_title(chinese, chinese).is_ok());
}

pub(crate) fn verify_translation_math(original: &str, translated: &str) -> Result<()> {
    let mut original_locations = MathLocations::default();
    let mut translated_locations = MathLocations::default();
    let original = bilingual_structure(original, &mut original_locations)?;
    let translated = bilingual_structure(translated, &mut translated_locations)?;
    let blocks: BTreeSet<_> = original_locations.inline.keys()
        .chain(translated_locations.inline.keys()).copied().collect();
    for block in blocks {
        let before = original_locations.inline.get(&block).map_or(&[][..], Vec::as_slice);
        let after = translated_locations.inline.get(&block).map_or(&[][..], Vec::as_slice);
        for index in 0..before.len().max(after.len()) {
            let expected = before.get(index);
            let actual = after.get(index);
            if expected.map(|row| &row.0) != actual.map(|row| &row.0) {
                let location = |row: Option<&(String, usize)>| row.map_or_else(|| "absent".into(),
                    |(formula, line)| format!("line {line} {formula:?}"));
                let kind = original["structure"].get(block - 1).or_else(|| translated["structure"].get(block - 1))
                    .and_then(Value::as_str).unwrap_or("unknown");
                anyhow::bail!("Inline formula difference in logical block {block} ({kind}), comparison position {}: source {}, translation {}",
                    index + 1, location(expected), location(actual));
            }
        }
    }
    let before = original["display_formulas"].as_array().context("Source display formulas")?;
    let after = translated["display_formulas"].as_array().context("Translation display formulas")?;
    for index in 0..before.len().max(after.len()) {
        let expected = original_locations.display.get(index);
        let actual = translated_locations.display.get(index);
        if before.get(index) != after.get(index) || expected.map(|position| position.0) != actual.map(|position| position.0) {
            let location = |position: Option<&(usize, usize, usize)>| position.map_or_else(|| "absent".into(),
                |(block, start, end)| format!("after logical block {block}, lines {start}–{end}"));
            anyhow::bail!("Display formula difference at position {}: source {}, translation {}",
                index + 1, location(expected), location(actual));
        }
    }
    let cells: BTreeSet<_> = original_locations.table_cells.keys()
        .chain(translated_locations.table_cells.keys()).collect();
    for &(table, sheet, row, column) in cells {
        let key = (table, sheet, row, column);
        let before = original_locations.table_cells.get(&key);
        let after = translated_locations.table_cells.get(&key);
        ensure!(before == after,
            "Rich Table formula or value difference at table {table}, sheet {sheet}, row {row}, column {column}: source table line {:?} {before:?}, translation table line {:?} {after:?}",
            original_locations.table_lines.get(table - 1), translated_locations.table_lines.get(table - 1));
    }
    let source_targets = original["targets"].as_array().context("Source link targets")?;
    let translation_targets = translated["targets"].as_array().context("Translation link targets")?;
    if source_targets != translation_targets {
        let index = source_targets.iter().zip(translation_targets).position(|(a, b)| a != b)
            .unwrap_or_else(|| source_targets.len().min(translation_targets.len()));
        anyhow::bail!(
            "Translation link target difference at reference {}: source {:?}, translation {:?}",
            index + 1, source_targets.get(index), translation_targets.get(index)
        );
    }
    Ok(())
}

pub(crate) fn verify_translation_affiliations(original: &str, translated: &str) -> Result<()> {
    fn affiliations(text: &str) -> Vec<String> {
        let lines = crate::inventory::visible(text.trim_start_matches('\u{feff}'), false);
        let marker = concat!("$", "{}^{");
        let mut entries = Vec::new();
        let mut starts: Vec<_> = lines.iter().enumerate()
            .filter_map(|(index, line)| crate::validate::heading(line).map(|_| index)).collect();
        starts.push(lines.len());
        for pair in starts.windows(2) {
            let [start, end] = [pair[0], pair[1]];
            let section = &lines[start + 1..end];
            let numbered: Vec<_> = section.iter().filter_map(|line| {
                let line = line.trim();
                let line = line.strip_prefix('>').map(str::trim_start).unwrap_or(line);
                let (number, name) = line.strip_prefix(marker)?.split_once("}$")?;
                (!number.is_empty() && number.chars().all(|c| c.is_ascii_alphanumeric() || c == ',')
                    && !name.trim().is_empty()).then(|| {
                    format!("{number} {}", name.split_whitespace().collect::<Vec<_>>().join(" "))
                })
            }).collect();
            if !numbered.is_empty() {
                entries.extend(numbered);
                continue;
            }
            if crate::validate::heading(&lines[start]).is_some_and(|(level, _)| level == 1) {
                // In the rendered main header, the first blank separates the
                // optional translated title from the author paragraph.
                let paragraphs = section.split(|line| line.trim().is_empty());
                if let Some(affiliation) = paragraphs.skip(1).filter(|p| !p.is_empty()).nth(1) {
                    entries.extend(affiliation.iter().filter(|line| !line.trim_start().starts_with('>'))
                        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" ")));
                }
            }
        }
        entries
    }
    ensure!(affiliations(original) == affiliations(translated),
        "Translated author affiliations must retain the source numbering and wording");
    Ok(())
}

#[test]
fn translated_affiliations_keep_source_wording() {
    let marker = concat!("$", "{}^{1}$");
    let original = format!("# Article\n\nAn Author\n\n{marker} Research Institute, Jülich\n\n## 1 Abstract\n");
    assert!(verify_translation_affiliations(&original,
        &original.replace("Research Institute", "Research  Institute")).is_ok());
    assert!(verify_translation_affiliations(&original,
        &original.replace("Research Institute, Jülich", "于利希研究中心")).is_err());
    let unnumbered = original.replace(&format!("{marker} "), "");
    assert!(verify_translation_affiliations(&unnumbered,
        &unnumbered.replace("Research Institute, Jülich", "于利希研究中心")).is_err());
    let letter_marker = concat!("$", "{}^{a}$");
    let supplement = format!("{original}\n## Supporting information\n\n{letter_marker} Example Institute\n");
    assert!(verify_translation_affiliations(&supplement,
        &supplement.replace("Example Institute", "示例研究所")).is_err());
}

#[derive(Default)]
struct MathLocations {
    inline: BTreeMap<usize, Vec<(String, usize)>>,
    display: Vec<(usize, usize, usize)>,
    table_cells: BTreeMap<(usize, usize, usize, usize), Vec<String>>,
    table_lines: Vec<usize>,
}

pub(crate) struct TableMath {
    inline: fancy_regex::Regex,
    display: regex::Regex,
    plain: fancy_regex::Regex,
}

impl TableMath {
    pub(crate) fn new() -> Result<Self> {
        let number = r"[+−-]?(?:[0-9]{1,3}(?:[ \u{a0}\u{202f}][0-9]{3})+|[0-9]+)(?:[.,][0-9]+)*(?:[eE][+−-]?[0-9]+)?[%％]?";
        let variable = r"[A-Za-z\p{Greek}]";
        let operand = format!(r"(?:{number}|{variable}\p{{No}}*)");
        let operators = r"(?:<=|>=|!=|[+−–*/×÷±=≠≈≤≥<>∝≡^\-])";
        let plain = fancy_regex::Regex::new(&format!(
            r"(?<![A-Za-z\p{{Greek}}\p{{N}}])(?:{operand}(?:\s*{operators}\s*{operand})+|{variable}\p{{No}}+)(?![A-Za-z\p{{Greek}}\p{{N}}])|{number}|\p{{No}}+"
        ))?;
        Ok(Self {
            inline: crate::translation_math::inline_regex()?,
            display: regex::Regex::new(r"(?s)\$\$[^$]*[\r\n][^$]*\$\$")?,
            plain,
        })
    }

    pub(crate) fn text_signature(&self, text: &str) -> Result<Vec<String>> {
        let mut math = Vec::new();
        let record_plain = |fragment: &str, math: &mut Vec<String>| -> Result<()> {
            for found in self.plain.find_iter(fragment) {
                math.push(found?.as_str().chars().filter(|ch| !ch.is_whitespace()).collect());
            }
            Ok(())
        };
        let mut spans = Vec::new();
        for formula in self.display.find_iter(text) {
            spans.push(formula.range());
        }
        for formula in self.inline.find_iter(text) {
            let formula = formula?;
            if !spans.iter().any(|span| formula.start() < span.end && formula.end() > span.start) {
                spans.push(formula.range());
            }
        }
        spans.sort_unstable_by_key(|span| span.start);
        let mut cursor = 0;
        for span in spans {
            record_plain(&text[cursor..span.start], &mut math)?;
            cursor = span.end;
            math.push(text[span].to_owned());
        }
        record_plain(&text[cursor..], &mut math)?;
        Ok(math)
    }
}

fn collect_table_math(tables: &[(usize, Value)], locations: &mut MathLocations) -> Result<()> {
    let signatures = TableMath::new()?;
    for (table, (line, data)) in tables.iter().enumerate() {
        locations.table_lines.push(*line);
        let sheets = if data["version"] == 3 {
            data["sheets"].as_array().context("Rich Table sheets")?.iter().collect::<Vec<_>>()
        } else {
            vec![data]
        };
        for (sheet, data) in sheets.into_iter().enumerate() {
            let columns = data["columns"].as_array().context("Rich Table columns")?;
            let rows = data["rows"].as_array().context("Rich Table rows")?;
            let mut column_numbers = BTreeMap::new();
            let mut record = |row: usize, column: usize, value: &Value| -> Result<()> {
                let math = if let Some(text) = value.as_str() {
                    signatures.text_signature(text)?
                } else if value.is_number() || value.is_boolean() {
                    vec![value.to_string()]
                } else {
                    Vec::new()
                };
                if !math.is_empty() {
                    locations.table_cells.insert((table + 1, sheet + 1, row, column), math);
                }
                Ok(())
            };
            for (column, value) in columns.iter().enumerate() {
                let id = value["id"].as_str().context("Rich Table column ID")?;
                ensure!(column_numbers.insert(id, column + 1).is_none(), "Duplicate Rich Table column ID {id}");
                record(0, column + 1, &value["name"])?;
            }
            for (row, value) in rows.iter().enumerate() {
                if let Some(cells) = value["cells"].as_object() {
                    for (column, value) in cells {
                        let column = *column_numbers.get(column.as_str()).context("Rich Table cell column ID")?;
                        record(row + 1, column, value)?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn bilingual_structure(text: &str, locations: &mut MathLocations) -> Result<Value> {
    let inventory = crate::inventory::inspect(text)?;
    collect_table_math(&inventory.rich_tables, locations)?;
    let counts = ["figures", "images", "equations", "tables", "bibliography"]
        .map(|key| (key, inventory.counts.get(key).copied().unwrap_or_default()))
        .into_iter().collect::<BTreeMap<_, _>>();
    let lines = crate::inventory::visible(text.trim_start_matches('\u{feff}'), false);
    let mut heading_targets = crate::syntax::HeadingTargets::default();
    let mut omitted = BTreeSet::new();
    let mut in_note = false;
    let mut body = false;
    let mut prose = false;
    let mut structure = Vec::new();
    let mut footers = Vec::new();
    let inline_math = crate::translation_math::inline_regex()?;
    let display_ranges: BTreeMap<_, _> = inventory.events.iter().flat_map(|(end, events)| {
        events.iter().filter_map(move |(kind, start)| (*kind == "formula").then_some((*start, *end)))
    }).collect();
    let mut display_end = 0;
    let mut display_formulas = Vec::new();
    let source_lines = text.trim_start_matches('\u{feff}').lines().collect::<Vec<_>>();
    let lists = regex::Regex::new(r"^(\s*)([-+*]|[0-9]+[.)])[ \t]+")?;
    for (index, raw) in lines.iter().enumerate() {
        let number = index + 1;
        let line = raw.trim();
        let quote = line.strip_prefix('>').map(str::trim_start);
        if quote.is_some_and(|line| line.starts_with("译注：") || line.starts_with("译注:")) {
            in_note = true;
        }
        if in_note && quote.is_some() {
            omitted.insert(number);
            continue;
        }
        in_note = false;
        if inventory.events.get(&number).is_some_and(|events| events.iter().any(|(kind, _)| *kind == "zotero_link")) {
            footers.extend(crate::syntax::scan_links(raw).into_iter().map(|link| link.href));
            prose = false;
            continue;
        }
        if let Some((level, title)) = crate::validate::heading(raw) {
            heading_targets.push(level, title);
            structure.push(format!("h{level}"));
            for formula in inline_math.find_iter(raw) {
                locations.inline.entry(structure.len()).or_default()
                    .push((formula?.as_str().to_owned(), number));
            }
            // The renderer emits an optional translation on the next line,
            // followed by the blank line separating the author block.
            if level == 1 && lines.get(index + 1).is_some_and(|row|
                !row.trim().is_empty() && crate::validate::heading(row).is_none()
                    && !row.contains("mailto:") && !row.starts_with('>'))
                && lines.get(index + 2).is_some_and(|row| row.trim().is_empty())
            {
                omitted.insert(number + 1);
            }
            body |= level >= 2;
            prose = false;
            continue;
        }
        if omitted.contains(&number) || !body {
            continue;
        }
        if line.is_empty() {
            prose = false;
            continue;
        }
        if number <= display_end {
            continue;
        }
        if let Some(end) = display_ranges.get(&number) {
            display_end = *end;
            if let Some(formula_lines) = source_lines.get(index..display_end) {
                display_formulas.push(formula_lines.iter().map(|line| line.trim_end())
                    .collect::<Vec<_>>().join("\n"));
                locations.display.push((structure.len(), number, display_end));
            }
            prose = false;
            continue;
        }
        if let Some(list) = lists.captures(raw) {
            let ordered = list[2].as_bytes()[0].is_ascii_digit();
            structure.push(format!("list:{}:{ordered}", crate::validate::indentation(&list[1])));
            prose = true;
        } else if !inventory.events.get(&number).is_some_and(|events| events.iter().any(|(kind, _)| *kind == "paragraph"))
            || crate::validate::whole_anchor(line).is_some() || crate::syntax::standalone_image(line)
            || matches!(line, "---" | "***" | "___")
        {
            prose = false;
            continue;
        }
        if !prose {
            structure.push("paragraph".into());
            prose = true;
        }
        for formula in inline_math.find_iter(raw) {
            locations.inline.entry(structure.len()).or_default()
                .push((formula?.as_str().to_owned(), number));
        }
    }
    let inline_formulas: BTreeMap<_, _> = locations.inline.iter_mut().map(|(block, formulas)| {
        formulas.sort_unstable();
        (*block, formulas.iter().map(|(formula, _)| formula.as_str()).collect::<Vec<_>>())
    }).collect();
    let targets = inventory.targets.iter().filter(|(_, _, line)| !omitted.contains(line))
        .map(|(kind, target, _)| {
            if *kind == "heading" {
                json!([kind, heading_targets.resolve(target).map(|id| id + 1)])
            } else {
                json!([kind, target])
            }
        }).collect::<Vec<_>>();
    let videos = inventory.resources.iter().filter_map(|(href, _, _)| {
        let extension = href.rsplit_once('.')?.1.to_ascii_lowercase();
        matches!(extension.as_str(), "mp4" | "webm" | "mov" | "m4v" | "avi" | "mkv")
            .then(|| href.replace('\\', "/"))
    }).collect::<std::collections::BTreeSet<_>>();
    Ok(json!({"anchors":inventory.anchors.keys().collect::<Vec<_>>(), "counts":counts,
        "dimensions":inventory.dimensions, "structure":structure, "targets":targets, "footers":footers,
        "inline_formulas":inline_formulas, "display_formulas":display_formulas,
        "display_formula_blocks":locations.display.iter().map(|position| position.0).collect::<Vec<_>>(),
        "table_math":locations.table_cells.iter().collect::<Vec<_>>(),
        "video_resources":videos}))
}

pub(crate) fn verify_zotero_footer(note: &str, translated: bool, legacy_readback: bool) -> Result<&str> {
    let inventory = crate::inventory::inspect(note)?;
    let (last, line) = note.lines().enumerate().filter(|(_, line)| !line.trim().is_empty()).last()
        .context("Publication is missing the Zotero footer")?;
    let label = crate::normalize::zotero_footer_label(translated);
    let (level, title) = crate::validate::heading(line).context("Zotero footer must be a heading")?;
    let (actual_label, uri) = title.strip_prefix('[').and_then(|s| s.strip_suffix(')'))
        .and_then(|s| s.split_once("](")).context("Malformed Zotero footer")?;
    let footer_lines = inventory.events.iter().filter(|(_, events)| {
        events.iter().any(|(kind, _)| *kind == "zotero_link")
    }).map(|(number, _)| *number).collect::<Vec<_>>();
    ensure!(footer_lines == [last + 1] && level == 2
        && (actual_label == label || (legacy_readback && translated && actual_label == "Zotero Item"))
        && crate::vault_library::parse_uri(uri).is_some(),
        "Publication requires one final Zotero item link with label {label}");
    Ok(uri)
}

pub fn verify_bilingual_pair(vault: &Path, source: &Value, translated: &Value) -> Result<Value> {
    let original = verify_source_publication(vault, source)?;
    let translation = verify_edition_publication(vault, translated, "translated_note", Some(source))?;
    fn media(verified: &Value) -> Result<BTreeMap<&str, &str>> {
        verified["verified_embeds"].as_array().context("Verified edition embeds")?.iter().map(|row| {
            Ok((row["relative_path"].as_str().context("Verified media path")?, hash(&row["sha256"])?))
        }).collect()
    }
    fn structure(verified: &Value, translated: bool) -> Result<Value> {
        let note = &verified["note"];
        let (bytes, _) = bounded(&path(&note["path"])?, hash(&note["sha256"])?)?;
        let note = std::str::from_utf8(&bytes)?;
        let errors = crate::validate::validate_note(note).into_iter()
            .filter(|f| matches!(f.code, "MATH_DOUBLE_SUPERSCRIPT" | "INVALID_SECTION_ANCHOR" | "INVALID_SECTION_LINK"))
            .collect::<Vec<_>>();
        ensure!(errors.is_empty(), "Invalid published formula or section link: {errors:?}");
        verify_zotero_footer(note, translated, true)?;
        bilingual_structure(note, &mut MathLocations::default())
    }
    let original_note = &original["note"];
    let translated_note = &translation["note"];
    let (original_bytes, _) = bounded(&path(&original_note["path"])?, hash(&original_note["sha256"])?)?;
    let (translated_bytes, _) = bounded(&path(&translated_note["path"])?, hash(&translated_note["sha256"])?)?;
    verify_translation_title(std::str::from_utf8(&original_bytes)?, std::str::from_utf8(&translated_bytes)?)?;
    let original_structure = structure(&original, false)?;
    let translation_structure = structure(&translation, true)?;
    let same_media = media(&original)? == media(&translation)?;
    let same_sequence = original["embed_sequence"] == translation["embed_sequence"];
    Ok(json!({
        "status": if original_structure == translation_structure && same_media && same_sequence { "verified" } else { "structure_mismatch" },
        "source_note":original["note"], "translated_note":translation["note"],
        "source_structure":original_structure, "translation_structure":translation_structure,
        "source_embeds":original["verified_embeds"], "translation_embeds":translation["verified_embeds"],
        "source_embed_sequence":original["embed_sequence"], "translation_embed_sequence":translation["embed_sequence"],
        "matching_embed_sequence":same_sequence,
        "matching_media_paths_and_hashes":same_media, "obsidian_rendering":"not_assessed",
        "source_fidelity":"not_assessed"
    }))
}

pub(crate) fn publish_standalone_checked(opt:PublishStandaloneOptions<'_>,receipt:Option<&Path>,mut progress:impl FnMut(usize,usize,&str))->Result<Value>{
    publish_edition(opt,receipt,"standalone_markdown",None,None,None,&mut progress)
}
pub(crate) fn publish_edition(opt:PublishStandaloneOptions<'_>,receipt:Option<&Path>,role:&str,source:Option<&Value>,previous:Option<&Value>,expected_media:Option<&Value>,mut progress:impl FnMut(usize,usize,&str))->Result<Value>{
    ensure!(opt.authorized,"Explicit write authorization required (authorized=true)");
    ensure!(matches!(role,"standalone_markdown"|"source_note"|"translated_note"),"Unknown publication role");
    ensure!(role=="standalone_markdown"||receipt.is_some(),"Edition publication requires the candidate acceptance receipt");
    ensure!((role=="translated_note")==source.is_some(),"Translation requires the same source receipt used to start translation");
    let root=actual_root(opt.vault).with_context(||format!("Invalid vault_root {}",opt.vault.display()))?;
    if role!="standalone_markdown" && opt.expected_existing_sha.is_some(){
        let prior=previous.context("Updating an edition requires the previous publication receipt")?;
        let (raw,_)=bounded(&path(&prior["path"])?,hash(&prior["sha256"])?)?;
        let prior=crate::parse_json(std::str::from_utf8(&raw)?)?;
        let dst=target(&root,opt.note_relative,false)?;
        ensure!(prior["status"]=="verified_file_write" && prior["scope"]==role &&
            prior["note"]["path"]==path_text(&dst)? && prior["note"]["sha256"].as_str()==opt.expected_existing_sha,
            "Previous publication receipt does not match this edition and expected note bytes");
    }
    crate::pipeline::ensure_outside_vault(&opt.backup_root.join("probe"))?;
    if !opt.backup_root.exists(){fs::create_dir_all(opt.backup_root).with_context(||format!("Create backup_root {}",opt.backup_root.display()))?;}
    if let Some(rep)=opt.report_output{
        crate::pipeline::ensure_outside_vault(rep)?;
        ensure!(!rep.starts_with(&root),"report_output must remain outside vault");
    }
    let published=source.map(|binding|verify_source_publication(&root,binding)).transpose()?;
    let plan=plan_edition(StandalonePlanOptions{
        vault:&root,
        literature_relative:opt.literature_relative,
        assets_relative:opt.assets_relative,
        note_relative:opt.note_relative,
        candidate:opt.candidate,
        resource_root:opt.resource_root,
        asset_source_dir:opt.asset_source_dir,
        backup_root:Some(opt.backup_root),
        expected_existing_sha:opt.expected_existing_sha,
        reuse_identical_assets:opt.reuse_identical_assets,
        disambiguate_conflicts:source.is_none()&&opt.disambiguate_conflicts,
        commit_request_output:None,
    },published.as_ref(),expected_media,&mut progress)?;
    if plan["preconditions_ready"]!=true{
        anyhow::bail!("Standalone publish preconditions failed: {}",serde_json::to_string_pretty(&plan["findings"])?);
    }
    let kwargs=&plan["commit_request"]["kwargs"];
    let cand_path=path(&kwargs["candidate_path"])?;
    let cand_sha=kwargs["expected_candidate_sha256"].as_str().context("planned candidate_sha256")?;
    let acceptance=receipt.map(|path|verify_acceptance(path,cand_sha)).transpose()
        .with_context(||format!("Check acceptance for planned candidate {}",cand_path.display()))?;
    if role!="standalone_markdown"{
        let (candidate, _) = bounded(&cand_path, cand_sha)?;
        let candidate = std::str::from_utf8(&candidate)?;
        let candidate_uri = verify_zotero_footer(candidate, role == "translated_note", false)?;
        if let Some(original) = &published {
            let note = &original["note"];
            let (bytes, _) = bounded(&path(&note["path"])?, hash(&note["sha256"])?)?;
            let original = std::str::from_utf8(&bytes)?;
            ensure!(verify_zotero_footer(original, false, false)? == candidate_uri,
                "Translated Zotero footer does not match the source item");
            verify_translation_title(original, candidate)?;
            verify_translation_math(original, candidate)?;
            verify_translation_affiliations(original, candidate)?;
        }
        let receipt=receipt.context("Edition acceptance receipt")?;
        let result=crate::pipeline::read_json(receipt)?;
        let request=receipt.parent().context("Acceptance directory")?.join("request.json");
        let (data,_)=bounded(&request,hash(&result["outputs"]["request.json"]["sha256"])?)?;
        let request=crate::parse_json(std::str::from_utf8(&data)?)?;
        ensure!(request["preserve_source_language"].as_bool().unwrap_or(false)==(role=="source_note") &&
            request.get("source_publication")==source,"Candidate acceptance belongs to a different edition or source publication");
    }
    let commit_res=commit_with_source(CommitOptions{
        vault:&root,
        backup_root:opt.backup_root,
        literature_relative:opt.literature_relative,
        assets_relative:opt.assets_relative,
        note_relative:opt.note_relative,
        candidate:&cand_path,
        candidate_sha:cand_sha,
        expected_existing_sha:opt.expected_existing_sha,
        resources:&kwargs["resources"],
        authorized:true,
        scope:role,
        workflow_run:None,
    },source,progress)?;
    ensure!(commit_res["status"]=="verified_file_write","Standalone commit failed: {}",commit_res["error"]);

    let target_path=commit_res["note"]["path"].as_str().unwrap_or("");
    let note_sha256=commit_res["note"]["sha256"].as_str().unwrap_or("");
    let created_count=commit_res["created_resources"].as_array().map_or(0,Vec::len);
    let reused_count=commit_res["reused_resources"].as_array().map_or(0,Vec::len);
    let mut report_file=Value::Null;
    if let Some(rep_path)=opt.report_output{
        if let Some(parent)=rep_path.parent().filter(|p|!p.as_os_str().is_empty()){fs::create_dir_all(parent)?;}
        let mut md=format!("# 文献发布回执（{}）\n\n",opt.note_relative);
        md.push_str(&format!("- 写入回读：`{}`\n",commit_res["status"].as_str().unwrap_or("")));
        if let Some(a)=&acceptance{
            for (label,key) in [("流水线状态","pipeline_status"),("机械验收","mechanical_status"),("来源覆盖","source_coverage"),("来源语义核对","source_fidelity")]{
                md.push_str(&format!("- {label}：`{}`\n",a[key].as_str().unwrap_or("not_assessed")));
            }
            if let Some(count)=a["review_prompts_total"].as_u64(){md.push_str(&format!("- 验收回执中的复核提示：{count} 条\n"));}
        }else{md.push_str("- 验收回执：未提供\n- 来源语义核对：`not_assessed`\n");}
        md.push_str(&format!("- 目标笔记：`{target_path}`\n"));
        md.push_str(&format!("- 笔记 SHA-256：`{note_sha256}`\n"));
        md.push_str(&format!("- 新建附件数：{created_count}，复用附件数：{reused_count}\n"));
        if let Some(embeds) = commit_res["verified_embeds"].as_array() {
            for embed in embeds {
                md.push_str(&format!("- 附件 `{}`（笔记行 {}）SHA-256 `{}`\n",
                    embed["relative_path"].as_str().context("Verified embed path")?, embed["lines"],
                    hash(&embed["sha256"])?));
            }
        }
        md.push_str("- Obsidian 客户端渲染：待人工确认。\n");
        if let Some(bk_dir)=commit_res["backup_directory"].as_str(){
            md.push_str(&format!("- 事务备份目录：`{bk_dir}`\n"));
        }
        if let Some(rc)=commit_res["receipt"]["path"].as_str().or_else(||commit_res["transaction"]["path"].as_str()){
            md.push_str(&format!("- 事务回执：`{rc}`\n"));
        }
        crate::pipeline::publish_replace(rep_path,md.as_bytes())?;
        report_file=check_ledger::bind_file(rep_path)?;
    }

    Ok(json!({
        "schema_version":1,
        "status":commit_res["status"],
        "publication_state":match role{"source_note"=>"source_published","translated_note"=>"translation_published",_=>"published"},
        "source_publication":if role=="source_note"{&commit_res["receipt"]}else{source.unwrap_or(&Value::Null)},
        "vault_write_verified":true,
        "full_workflow_accepted":commit_res["full_workflow_accepted"],
        "acceptance":acceptance,
        "target_path":target_path,
        "note_sha256":note_sha256,
        "resource_counts":{"created":created_count,"reused":reused_count},
        "verified_embeds":commit_res["verified_embeds"],
        "embed_sequence":commit_res["embed_sequence"],
        "obsidian_rendering":"not_assessed",
        "candidate_rewritten":plan["candidate_rewritten"],
        "rewritten_assets":plan["rewritten_assets"],
        "commit":commit_res,
        "report_file":report_file,
        "post_commit_action":"report_written_facts_only_do_not_poll_obsidian_cli",
        "source_fidelity":"not_assessed",
    }))
}

#[cfg(test)]
mod tests{
    #[test]
    fn wiki_embeds_preserve_literal_path_order_and_repeats() {
        let note = "![[media/a%20b.png|200]] ![[media/b.png]] ![[media/a%20b.png]]\n![other](media/a%20b.png)\n";
        let occurrences = super::embed_occurrences(note, false).unwrap();
        assert_eq!(occurrences, [
            ("media/a%20b.png".to_owned(), 1), ("media/b.png".to_owned(), 1),
            ("media/a%20b.png".to_owned(), 1), ("media/a b.png".to_owned(), 2),
        ]);
        assert_eq!(super::group_embed_lines(&occurrences)["media/a%20b.png"], [1, 1]);
        assert!(super::embed_occurrences(note, true).is_err());
    }

    #[test]
    fn publication_fails_for_unparsed_embeds_and_ignores_quoted_syntax() {
        for note in ["![Figure][asset]\n\n[asset]: media/a.png\n", "<img src=\"media/a.png\">\n"] {
            let error = super::embed_occurrences(note, false).unwrap_err().to_string();
            assert!(error.contains("(1, 1)"), "{error}");
        }
        let literal = "`![Figure][asset]`\n```text\n<img src=\"media/a.png\">\n```\n<!-- ![[media/missing.png]] -->\n";
        assert!(super::embed_occurrences(literal, true).unwrap().is_empty());
    }

    #[test]
    fn math_checks_heading_reordering_and_block_boundaries() {
        let original = "# Paper\n\n## Heading $h$\n\nOne $a$ and $$b$$ and $a$.\n\nTwo $c$.\n";
        let reordered = "# Paper\n\n## Heading $h$\n\nOne $$b$$ and $a$ and $a$.\n\nTwo $c$.\n";
        assert!(super::verify_translation_math(original, reordered).is_ok());
        assert!(super::verify_translation_math(original, &reordered.replace("$h$", "$q$")).is_err());
        let moved = reordered.replace("and $a$.", ".").replace("Two $c$.", "Two $c$ and $a$.");
        assert!(super::verify_translation_math(original, &moved).is_err());
    }

    #[test]
    fn display_math_interprets_paragraph_boundaries_independently_of_line_numbers() {
        let original = "# Paper\n\n## Abstract\n\nParagraph A.\n\n$$\nx=1\n$$\n\nParagraph B.\n";
        let unchanged = "# Paper\n\n## 摘要\n\n第一段正文\n换行继续。\n\n$$\nx=1\n$$\n\n第二段正文。\n";
        super::verify_translation_math(original, unchanged).unwrap();
        let moved = "# Paper\n\n## 摘要\n\n第一段正文\n换行继续。\n\n第二段正文。\n\n$$\nx=1\n$$\n";
        let error = super::verify_translation_math(original, moved).unwrap_err().to_string();
        assert!(error.contains("source after logical block 3, lines 7–9")
            && error.contains("translation after logical block 4, lines 10–12"), "{error}");
    }

    #[test]
    fn translation_math_checks_rich_table_cell_positions_and_values() {
        fn note(header: &str, first: &str, second: &str, third: &str) -> String {
            let data = serde_json::json!({
                "version": 2, "locked": true, "theme": "grid",
                "columns": [{"id":"a", "name":header}, {"id":"b", "name":"$y$"}, {"id":"c", "name":"Value"}],
                "rows": [{"id":"r1", "cells":{"a":first, "b":second, "c":third}}]
            });
            format!("# Paper\n\n## Results\n\n{}", crate::yaml_emit::rich_table(&data, "tbl-1", true, "\n").unwrap())
        }
        let original = note("Source formula", "Result $x^2$", "Fit: x² = 12.5; estimated.", "Mean: 12 ± 3");
        let translated = note("公式", "结果 $x^2$", "拟合（x²=12.5），估算值。", "均值：12±3");
        super::verify_translation_math(&original, &translated).unwrap();
        for (candidate, column) in [
            (note("公式", "结果 $x^3$", "x² = 12.5", "12 ± 3"), 1),
            (note("公式", "结果 $x^2$", "x³ = 12.5", "12 ± 3"), 2),
            (note("公式", "结果 $x^2$", "y² = 12.5", "12 ± 3"), 2),
            (note("公式", "结果 $x^2$", "x² ≠ 12.5", "12 ± 3"), 2),
            (note("公式", "结果 $x^2$", "x² = 12.6", "12 ± 3"), 2),
            (note("公式", "结果 $x^2$", "x² = 12.5", "3 ± 12"), 3),
            (note("公式", "标签", "x² = 12.5", "12 ± 3；结果 $x^2$"), 1),
        ] {
            let error = super::verify_translation_math(&original, &candidate).unwrap_err().to_string();
            assert!(error.contains(&format!("table 1, sheet 1, row 1, column {column}"))
                && error.contains("table line Some(5)"), "{error}");
        }
    }

    #[test]
    fn strict_footer_validates_uri_and_readback_allows_legacy_translated_label() {
        let old = "# Paper\n\n## [Zotero Item](zotero://select/library/items/ABC12345)\n";
        assert!(super::verify_zotero_footer(old, true, true).is_ok());
        assert!(super::verify_zotero_footer(old, true, false).is_err());
        assert!(super::verify_zotero_footer(&old.replace("library/items/ABC12345", "foo"), false, false).is_err());
    }

    #[test]
    fn bilingual_structure_ignores_translation_extras_but_checks_dropped_sections() {
        let source = "# Original\n\nAuthor\n\n## First\n\n[Next](#Second) here.\n\n- Item\n\n## Second\n\nParagraph. ^p2\n\n---\n\n## [Zotero Item](zotero://select/library/items/ABC12345)\n";
        let translated = "# Original\n中文译名\n\nAuthor\n\n## 第一\n\n[下一节](#第二) 正文。\n\n> 译注：补充说明\n> 续行\n\n- 列表项\n\n## 第二\n\n第二节。 ^p2\n\n---\n\n## [Zotero原条目](zotero://select/library/items/ABC12345)\n";
        let structure = |text: &str| super::bilingual_structure(text, &mut super::MathLocations::default()).unwrap();
        let expected = structure(source);
        assert_eq!(structure(translated), expected);
        for changed in [
            translated.replace("## 第二", "### 第二"),
            translated.replace("- 列表项\n\n", ""),
            translated.replace("## 第二\n\n第二节。 ^p2\n\n", ""),
            translated.replace("[下一节](#第二)", "下一节"),
        ] {
            assert_ne!(structure(&changed), expected);
        }
    }

    #[test]
    fn rejects_reordered_mixed_syntax_links_on_the_same_line() {
        let headings = "## 1 First\n\n## 2 Second\n\n";
        let source = format!("{headings}[[#1 First|first]] then [second](<#2 Second>).");
        let equivalent = format!("{headings}[first](<#1 First>) then [[#2 Second|second]].");
        let reversed = format!("{headings}[second](<#2 Second>) then [[#1 First|first]].");
        super::verify_translation_math(&source, &equivalent).unwrap();
        let failure = super::verify_translation_math(&source, &reversed).unwrap_err();
        assert!(failure.to_string().contains("link target difference at reference 1"));
    }

    use super::*;
    thread_local! {
        static TRANSACTION_TEST_HOME:std::cell::RefCell<Option<PathBuf>>=const { std::cell::RefCell::new(None) };
    }
    pub(super) fn transaction_state_root()->Result<PathBuf>{
        TRANSACTION_TEST_HOME.with(|home|crate::user_profile::state_root_from(home.borrow().clone()))
    }
    struct PublicationFixture(tempfile::TempDir);
    impl PublicationFixture{
        fn new()->Self{
            let project=Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
            let directory=tempfile::tempdir_in(project).unwrap();
            TRANSACTION_TEST_HOME.with(|state|assert!(state.replace(Some(directory.path().join("home"))).is_none()));
            Self(directory)
        }
        fn path(&self)->&Path{self.0.path()}
    }
    impl Drop for PublicationFixture{
        fn drop(&mut self){TRANSACTION_TEST_HOME.with(|state|{state.take();});}
    }
    #[test]
    fn translation_start_rechecks_source_note_and_supplement_media() {
        let root=Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let tmp=tempfile::tempdir_in(root).unwrap();
        let vault=tmp.path().join("vault");
        for dir in [".obsidian","source","media"] { fs::create_dir_all(vault.join(dir)).unwrap(); }
        let note=new_bytes(&vault.join("source/paper.md"),b"![[media/figS1.png]]\n![[media/videoS1.mp4]]\n").unwrap();
        let copy=new_bytes(&tmp.path().join("source.md"),&fs::read(vault.join("source/paper.md")).unwrap()).unwrap();
        let mut resources=Vec::new();
        for file in ["media/figS1.png","media/videoS1.mp4"] {
            let b=new_bytes(&vault.join(file),file.as_bytes()).unwrap();
            resources.push(json!({"relative_path":file,"expected_sha256":b["sha256"]}));
        }
        let transaction=journal(&tmp.path().join("transaction.json"),&json!({"scope":"source_note",
            "vault_root":vault,"literature_relative":"source","note_relative":"source/paper.md","assets_relative":"media",
            "candidate":copy,"candidate_copy":copy,"resources":resources})).unwrap();
        let receipt=journal(&tmp.path().join("write-receipt.json"),&json!({"status":"verified_file_write",
            "scope":"source_note","transaction":transaction,"note":note})).unwrap();
        assert_eq!(verify_source_publication(&vault,&receipt).unwrap()["translation_input"],copy);
        let verified = verify_source_publication(&vault, &receipt).unwrap();
        assert_eq!(verified["verified_embeds"][0]["lines"], json!([1]));
        let error = verify_readback_embeds(&vault, &vault.join("media"), &vault.join("source/paper.md"),
            hash(&note["sha256"]).unwrap(), &resources[..1], true).unwrap_err().to_string();
        assert!(error.contains("media/videoS1.mp4") && error.contains("[2]"), "{error}");
        fs::write(vault.join("media/videoS1.mp4"),b"edited").unwrap();
        let error = verify_source_publication(&vault,&receipt).unwrap_err().to_string();
        assert!(error.contains("media/videoS1.mp4") && error.contains("[2]"), "{error}");
        fs::write(vault.join("media/videoS1.mp4"),b"media/videoS1.mp4").unwrap();
        fs::write(vault.join("source/paper.md"),b"manual edit").unwrap();
        assert!(verify_source_publication(&vault,&receipt).is_err());
    }

    #[test]
    fn publish_requires_the_candidate_and_acceptance_bound_by_the_receipt(){
        let tmp=tempfile::tempdir().unwrap();
        let audit=tmp.path().join("acceptance.json");
        let result=tmp.path().join("result.json");
        let accepted=crate::files::digest(b"accepted");
        let write_receipt=|status:&str|{
            let bytes=serde_json::to_vec(&json!({"mechanical_status":status,"source_coverage":"not_assessed","source_fidelity":"not_assessed","review_prompts":[{"code":"SOURCE_FIDELITY"}],"inputs":{"candidate_sha256":accepted}})).unwrap();
            fs::write(&audit,&bytes).unwrap();
            fs::write(&result,json!({"status":"needs_attention","outputs":{"normalized.md":{"sha256":accepted},
                "acceptance.json":{"sha256":crate::files::digest(&bytes)}}}).to_string()).unwrap();
        };
        write_receipt("pass");
        let facts=verify_acceptance(&result,&accepted).unwrap();
        assert_eq!(facts,json!({"pipeline_status":"needs_attention","mechanical_status":"pass","source_coverage":"not_assessed","source_fidelity":"not_assessed","review_prompts_total":1}));
        assert!(verify_acceptance(&result,&crate::files::digest(b"edited")).is_err());
        fs::write(&audit,b"{}").unwrap();
        assert!(verify_acceptance(&result,&accepted).is_err());
        write_receipt("fail");
        assert!(verify_acceptance(&result,&accepted).is_err());
    }
    #[test]
    fn standalone_planner_reuses_identical_disambiguates_conflicts_and_commits(){
        let dir=PublicationFixture::new();
        let vault=dir.path().join("vault");
        let backup=dir.path().join("backup");
        let work=dir.path().join("work");
        fs::create_dir_all(vault.join(".obsidian")).unwrap();
        fs::create_dir_all(vault.join("03_Literature/Assets/Paper")).unwrap();
        fs::create_dir_all(&backup).unwrap();
        fs::create_dir_all(work.join("03_Literature/Assets/Paper")).unwrap();

        let same_bytes=b"same-image-bytes";
        let conflict_old=b"old-existing-asset";
        let conflict_new=b"new-replacement-asset";
        let fresh_bytes=b"fresh-asset-bytes";

        fs::write(vault.join("03_Literature/Assets/Paper/same.png"),same_bytes).unwrap();
        fs::write(vault.join("03_Literature/Assets/Paper/diff.png"),conflict_old).unwrap();

        fs::write(work.join("03_Literature/Assets/Paper/same.png"),same_bytes).unwrap();
        fs::write(work.join("03_Literature/Assets/Paper/diff.png"),conflict_new).unwrap();
        fs::write(work.join("03_Literature/Assets/Paper/fresh.png"),fresh_bytes).unwrap();

        let cand=work.join("note.md");
        let md=concat!(
            "---\ntype: literature-note\n---\n\n# Title\n\n",
            "![s](03_Literature/Assets/Paper/same.png)\n\n",
            "![d](03_Literature/Assets/Paper/diff.png)\n\n",
            "![f](03_Literature/Assets/Paper/fresh.png)\n"
        );
        fs::write(&cand,md).unwrap();
        let req_out=work.join("commit-request.json");

        let plan=plan_standalone(StandalonePlanOptions{
            vault:&vault,
            literature_relative:"03_Literature",
            assets_relative:"03_Literature/Assets",
            note_relative:"03_Literature/Paper.md",
            candidate:&cand,
            resource_root:&work,
            asset_source_dir:None,
            backup_root:Some(&backup),
            expected_existing_sha:None,
            reuse_identical_assets:true,
            disambiguate_conflicts:true,
            commit_request_output:Some(&req_out),
        },|_,_,_|{}).unwrap();

        assert_eq!(plan["preconditions_ready"],true,"{plan}");
        assert_eq!(plan["vault_modified"],false);
        assert_eq!(plan["candidate_rewritten"],true);
        assert_eq!(plan["commit_request"]["kwargs"]["authorized"],false);
        assert!(req_out.exists());

        // Vault remains unmodified after planning
        assert_eq!(fs::read(vault.join("03_Literature/Assets/Paper/diff.png")).unwrap(),conflict_old);
        assert!(!vault.join("03_Literature/Paper.md").exists());

        let new_rel=plan["rewritten_assets"][0]["to"].as_str().unwrap();
        assert!(new_rel.starts_with("03_Literature/Assets/Paper/diff-"));
        assert!(!fs::read_to_string(&cand).unwrap().contains(new_rel));
        let planned_path=path(&plan["commit_request"]["kwargs"]["candidate_path"]).unwrap();
        assert!(fs::read_to_string(&planned_path).unwrap().contains(new_rel));

        // Commit using the planned resources
        let kwargs=&plan["commit_request"]["kwargs"];
        let commit_res=commit(CommitOptions{
            vault:&vault,
            backup_root:&backup,
            literature_relative:"03_Literature",
            assets_relative:"03_Literature/Assets",
            note_relative:"03_Literature/Paper.md",
            candidate:&planned_path,
            candidate_sha:kwargs["expected_candidate_sha256"].as_str().unwrap(),
            expected_existing_sha:None,
            resources:&kwargs["resources"],
            authorized:true,
            scope:"standalone_markdown",
            workflow_run:None,
        },|_,_,_|{}).unwrap();

        assert_eq!(commit_res["status"],"verified_file_write");
        assert!(vault.join("03_Literature/Paper.md").exists());
        assert_eq!(fs::read(vault.join(new_rel)).unwrap(),conflict_new);
        assert_eq!(fs::read(vault.join("03_Literature/Assets/Paper/diff.png")).unwrap(),conflict_old);
    }

    #[test]
    fn publish_standalone_auto_creates_backup_resolves_flat_assets_and_writes_report(){
        let dir=PublicationFixture::new();
        let vault=dir.path().join("vault");
        let missing_backup=dir.path().join("new-backups/tx");
        let work=dir.path().join("work");
        let flat_assets=dir.path().join("flat-assets");
        fs::create_dir_all(vault.join(".obsidian")).unwrap();
        fs::create_dir_all(vault.join("文献/attachments")).unwrap();
        fs::create_dir_all(&work).unwrap();
        fs::create_dir_all(&flat_assets).unwrap();

        let fig_bytes=b"png-placeholder-bytes";
        fs::write(flat_assets.join("fig1.png"),fig_bytes).unwrap();
        let cand=work.join("candidate.md");
        fs::write(&cand,"---\ntype: paper\n---\n\n# Title\n\n![[文献/attachments/2024/Fan/abcd/fig1.png]]\n").unwrap();
        let rep=work.join("report.md");

        let res=publish_standalone(PublishStandaloneOptions{
            vault:&vault,
            backup_root:&missing_backup,
            literature_relative:"文献",
            assets_relative:"文献/attachments",
            note_relative:"文献/2024-Fan-Test.md",
            candidate:&cand,
            resource_root:&work,
            asset_source_dir:Some(&flat_assets),
            expected_existing_sha:None,
            reuse_identical_assets:true,
            disambiguate_conflicts:true,
            authorized:true,
            report_output:Some(&rep),
        },|_,_,_|{}).unwrap();
        assert_eq!(res["vault_write_verified"],true);
        assert!(res["target_path"].as_str().is_some_and(|s|s.ends_with("2024-Fan-Test.md")),"{res}");
        assert!(res["note_sha256"].as_str().is_some_and(|s|s.len()==64),"{res}");
        assert!(missing_backup.is_dir());
        assert!(vault.join("文献/2024-Fan-Test.md").is_file());
        assert_eq!(fs::read(vault.join("文献/attachments/2024/Fan/abcd/fig1.png")).unwrap(),fig_bytes);
        assert!(rep.is_file());
        let rep_text=fs::read_to_string(&rep).unwrap();
        assert!(rep_text.contains("verified_file_write")&&rep_text.contains("新建附件数：1"),"{rep_text}");
    }
}
