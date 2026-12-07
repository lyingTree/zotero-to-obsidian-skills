//! User state lives under the per-user runtime root `~/.z2o`.
#[cfg(not(windows))]
use crate::acceptance;
use crate::{check_write, files, path_text, pipeline, zotero_local};
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

pub const SKILL: &str = "literature-zotero2obsidian";
pub const RELATIVE: &str = "profile.json";
pub const STATE_DIR: &str = ".z2o";
/// Legacy skill-local location, migrated into `~/.z2o` on first touch.
const LEGACY_RELATIVE: &str = "user/profile.json";
const MAX_BYTES: u64 = 256 * 1024;
const PATH_FIELDS: &[&str] = &[
    "zotero_local_api",
    "zotero_data_dir",
    "zotero_storage_dir",
    "obsidian_vault_root",
    "literature_root",
    "source_note_root",
    "translation_note_root",
    "template_root",
    "glossary_path",
    "assets_resource_dir",
    "work_root",
    "obsidian_cli",
];

pub(crate) fn state_root() -> Result<PathBuf> {
    state_root_from(None)
}
/// Resolve `~/.z2o` from an explicit home override (tests pass a temp dir so
/// they never mutate the process-wide environment), then `Z2O_HOME`, then the
/// platform home. Every production entry point goes through this one function
/// so config, OCR and the runner can never resolve different directories.
pub(crate) fn state_root_from(home: Option<PathBuf>) -> Result<PathBuf> {
    let home = home
        .or_else(|| {
            std::env::var_os("Z2O_HOME")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| {
            let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
            std::env::var_os(key)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })
        .context("Cannot resolve the user home directory for ~/.z2o; set Z2O_HOME")?;
    #[cfg(windows)]
    let home = files::win32_entry_path(&home)?;
    #[cfg(not(windows))]
    let home = std::path::absolute(home)?;
    Ok(home.join(STATE_DIR))
}
/// Resolve the skill directory only to locate legacy state for migration. The
/// skill tree is never written; all persistent state lives under `~/.z2o`.
fn skill_root(explicit:Option<&Path>)->Result<PathBuf>{
    if let Some(p)=explicit{
        let c=files::canonical(p)?;
        let nested=c.join(SKILL);
        if !c.join("SKILL.md").is_file()&&nested.join("SKILL.md").is_file(){
            return files::canonical(&nested);
        }
        return Ok(c);
    }
    let exe=files::canonical(&std::env::current_exe()?)?;
    let runtime=exe.parent().context("runtime directory")?;
    let root=runtime.parent().context("skill directory")?;
    ensure!(root.file_name().and_then(|s|s.to_str())==Some(SKILL),
        "Cannot locate {SKILL} from the running executable; pass skill_root explicitly");
    files::canonical(root)
}
/// One-time, idempotent migration of a legacy skill-local profile into
/// `~/.z2o`. Called by the installer before replacing an old skill and by the
/// runtime after an executable update. Never overwrites an
/// existing `~/.z2o/profile.json` and never writes inside the skill tree.
pub fn migrate_legacy(skill_root:Option<&Path>)->Result<Value>{
    migrate_legacy_in(skill_root,None)
}
/// Like [`migrate_legacy`] but resolves `~/.z2o` from an explicit home override
/// (tests pass a temp dir so they never mutate the process-wide environment).
pub fn migrate_legacy_in(skill_root:Option<&Path>,home:Option<&Path>)->Result<Value>{
    let root=match skill_root{
        Some(p)=>self::skill_root(Some(p))?,
        None=>self::skill_root(None)?,
    };
    migrate_legacy_from(&root,home)
}
// Existing state is authoritative. Stop on unreadable or invalid state and
// leave both files untouched so the owner can recover the original profile.
fn valid_state_present(target: &Path) -> Result<bool> {
    let inspect = || -> Result<bool> {
        match fs::symlink_metadata(target) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            result => {
                let meta = result?;
                ensure!(
                    meta.is_file() && !files::is_linked(target, &meta),
                    "expected a regular profile file"
                );
                ensure!(meta.len() <= MAX_BYTES, "profile exceeds size budget");
            }
        }
        let mut bytes = Vec::new();
        fs::File::open(target)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= MAX_BYTES,
            "profile exceeds size budget"
        );
        let mut profile =
            crate::parse_json(std::str::from_utf8(&bytes)?.trim_start_matches('\u{feff}'))?;
        normalize_profile_paths(&mut profile)?;
        validate(&profile)?;
        Ok(true)
    };
    inspect().with_context(|| {
        format!(
            "Cannot use state profile {}",
            files::public_path(target).display()
        )
    })
}

fn migrate_legacy_from(root:&Path,home:Option<&Path>)->Result<Value>{
    let legacy=root.join(LEGACY_RELATIVE);
    let target=state_root_from(home.map(Path::to_path_buf))?.join(RELATIVE);
    let state_present = valid_state_present(&target)?;
    if !legacy.try_exists()?{
        return Ok(json!({"migrated":false,"reason":"no_legacy"}));
    }
    if state_present {
        return Ok(json!({"migrated":false,"reason":"state_present"}));
    }
    ensure!(fs::metadata(&legacy)?.len()<=MAX_BYTES,"legacy profile exceeds size budget");
    let raw=fs::read(&legacy)?;
    ensure!(raw.len() as u64<=MAX_BYTES,"legacy profile exceeds size budget");
    let mut profile = crate::parse_json(std::str::from_utf8(&raw)?.trim_start_matches('\u{feff}'))?;
    let changed = normalize_profile_paths(&mut profile)?;
    validate(&profile)?;
    let parent=target.parent().context("state root")?;
    let target = check_write::ensure_state_path(parent)?.join(RELATIVE);
    // Re-check the destination only under the lock so two migrators cannot both publish.
    let _lock=check_write::lock_target(&target)?;
    if valid_state_present(&target)? {
        return Ok(json!({"migrated":false,"reason":"state_present"}));
    }
    validate(&profile)?;
    let raw = if changed {
        serde_json::to_vec(&profile)?
    } else {
        raw
    };
    pipeline::publish_replace(&target,&raw)?;
    Ok(json!({"migrated":true,"from":path_text(&legacy)?,"to":path_text(&target)?}))
}
pub fn defaults()->Value{
    json!({
        "schema_version":1,
        "skill":SKILL,
        "paths":{
            "zotero_local_api":"http://127.0.0.1:23119/api",
            "zotero_data_dir":null,
            "zotero_storage_dir":null,
            "obsidian_vault_root":null,
            "literature_root":null,
            "source_note_root":null,
            "translation_note_root":null,
            "template_root":null,
            "glossary_path":null,
            "assets_resource_dir":null,
            "work_root":null,
            "obsidian_cli":null
        },
        "zotero_library":null,
        "templates":{},
        "preferences":{
            "formula_table_enhancement":"bundled",
            "arxiv_tex_auto":true,
            "transparent_figure":"preserve_original"
        },
        "provenance":{"recorded_by":"first_run_discovery","notes":[]},
        "updated_at":null
    })
}
fn merge(base:&mut Value,patch:&Value){
    if let (Some(a),Some(b))=(base.as_object_mut(),patch.as_object()){
        for (k,v) in b{
            match (a.get_mut(k),v){
                (Some(Value::Object(old)),Value::Object(new))=>merge_value(old,new),
                _=>{a.insert(k.clone(),v.clone());}
            }
        }
    }
}
fn merge_value(base:&mut Map<String,Value>,patch:&Map<String,Value>){
    for (k,v) in patch{
        match (base.get_mut(k),v){
            (Some(Value::Object(old)),Value::Object(new))=>merge_value(old,new),
            _=>{base.insert(k.clone(),v.clone());}
        }
    }
}
fn looks_like_item_work_dir(p:&Path)->bool{
    let Some(name)=p.file_name().and_then(|s|s.to_str()) else{return false;};
    if matches!(name,"work"|"output"){return true;}
    if p.join("work").join("run.json").exists() || p.join("output").join("candidate.md").exists(){return true;}
    if let Some((_,tail))=name.rsplit_once('-'){
        if tail.len()==8 && tail.bytes().all(|b|b.is_ascii_uppercase()||b.is_ascii_digit()){
            return true;
        }
    }
    false
}
#[cfg(windows)]
fn windows_path_within(work: &Path, vault: &Path) -> bool {
    use std::ffi::{c_void, OsStr};
    use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle};

    #[repr(C)]
    #[derive(Default)]
    struct HandleInfo {
        attrs: u32,
        times: [u32; 6],
        volume: u32,
        size: [u32; 2],
        links: u32,
        index: [u32; 2],
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(handle: *mut c_void, info: *mut HandleInfo) -> i32;
        fn CompareStringOrdinal(a: *const u16, n: i32, b: *const u16, m: i32, ignore: i32) -> i32;
    }
    fn ordinal(a: &OsStr, b: &OsStr) -> bool {
        let a: Vec<_> = a.encode_wide().collect();
        let b: Vec<_> = b.encode_wide().collect();
        unsafe {
            CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, 1) == 2
        }
    }
    fn identity(path: &Path) -> std::io::Result<(u32, [u32; 2])> {
        let file = fs::OpenOptions::new()
            .access_mode(0)
            .custom_flags(0x02000000)
            .open(path)?;
        let mut info = HandleInfo::default();
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok((info.volume, info.index))
    }
    // A local SMB share can start below the vault. Resolve its configured
    // local root for comparison only; callers continue using the original path.
    fn local_share(path: &Path) -> Option<PathBuf> {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        use std::path::{Component, Prefix};
        #[repr(C)]
        struct ShareInfo {
            name: *const u16,
            kind: u32,
            remark: *const u16,
            permissions: u32,
            max_uses: u32,
            uses: u32,
            path: *const u16,
            password: *const u16,
        }
        #[link(name = "netapi32")]
        extern "system" {
            fn NetShareGetInfo(
                server: *const u16,
                share: *const u16,
                level: u32,
                info: *mut *mut ShareInfo,
            ) -> u32;
            fn NetApiBufferFree(info: *mut c_void) -> u32;
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GetComputerNameW(name: *mut u16, len: *mut u32) -> i32;
        }
        let mut parts = path.components();
        let Component::Prefix(prefix) = parts.next()? else {
            return None;
        };
        let Prefix::VerbatimUNC(server, share) = prefix.kind() else {
            return None;
        };
        if !ordinal(server, OsStr::new("localhost")) {
            let mut name = [0; 256];
            let mut len = name.len() as u32;
            if unsafe { GetComputerNameW(name.as_mut_ptr(), &mut len) } == 0
                || !ordinal(server, &OsString::from_wide(&name[..len as usize]))
            {
                return None;
            }
        }
        let name: Vec<_> = share.encode_wide().chain(Some(0)).collect();
        let mut info = std::ptr::null_mut();
        if unsafe { NetShareGetInfo(std::ptr::null(), name.as_ptr(), 2, &mut info) } != 0 {
            return None;
        }
        // NetShareGetInfo owns a NUL-terminated path until NetApiBufferFree.
        let root = unsafe {
            let raw = (*info).path;
            let mut len = 0;
            if !raw.is_null() && (*info).kind & 0xff == 0 {
                while *raw.add(len) != 0 {
                    len += 1;
                }
            }
            let root = (len > 0).then(|| OsString::from_wide(std::slice::from_raw_parts(raw, len)));
            NetApiBufferFree(info.cast());
            root?
        };
        parts.next(); // rooted UNC separator
        Some(Path::new(&root).join(parts.as_path()))
    }
    fn split(path: &Path) -> std::io::Result<(PathBuf, PathBuf)> {
        let path = files::windows_path(path, true)?;
        let path = local_share(&path).unwrap_or(path);
        for ancestor in path.ancestors() {
            match fs::canonicalize(ancestor) {
                Ok(real) => return Ok((real, path.strip_prefix(ancestor).unwrap().to_owned())),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            }
        }
        Err(std::io::ErrorKind::NotFound.into())
    }
    fn check(work: &Path, vault: &Path) -> std::io::Result<bool> {
        let (work, tail) = split(work)?;
        let (vault, suffix) = split(vault)?;
        let vault_id = identity(&vault)?;
        for ancestor in work.ancestors() {
            if identity(ancestor)? == vault_id {
                let relative = work.strip_prefix(ancestor).unwrap().join(&tail);
                let mut parts = relative.components();
                return Ok(suffix.components().all(|v| {
                    parts
                        .next()
                        .is_some_and(|w| ordinal(v.as_os_str(), w.as_os_str()))
                }));
            }
        }
        Ok(false)
    }
    check(work, vault).unwrap_or(true)
}

fn work_inside_vault(work: &Path, vault: &Path) -> bool {
    #[cfg(windows)]
    {
        windows_path_within(work, vault)
    }
    #[cfg(not(windows))]
    {
        let w = acceptance::resolve(work).unwrap_or_else(|_| work.to_path_buf());
        let v = acceptance::resolve(vault).unwrap_or_else(|_| vault.to_path_buf());
        w.starts_with(&v)
    }
}

fn ensure_work_outside(work: &Path, vault: Option<&str>) -> Result<()> {
    let Some(vault) = vault.map(Path::new) else {
        return Ok(());
    };
    #[cfg(windows)]
    if !vault.is_absolute()
        && vault
            .as_os_str()
            .as_encoded_bytes()
            .get(..2)
            .is_some_and(|s| s.iter().all(|b| matches!(b, b'/' | b'\\')))
    {
        files::win32_entry_path(vault)?;
    }
    if vault.is_absolute() {
        ensure!(
            !work_inside_vault(work, vault),
            "paths.work_root must reside strictly outside obsidian_vault_root"
        );
    }
    Ok(())
}

#[cfg(windows)]
fn normalize_profile_paths(profile: &mut Value) -> Result<bool> {
    let mut changed = false;
    for group in ["/paths", "/templates", "/preferences/confirmed_asset_location"] {
        if let Some(fields) = profile.pointer_mut(group).and_then(Value::as_object_mut) {
            for (key, value) in fields {
                let Some(raw) = value.as_str() else { continue };
                if key != "zotero_local_api" && raw.starts_with(r"\\?\") {
                    *value = json!(path_text(&files::win32_entry_path(Path::new(raw))?)?);
                    changed = true;
                }
            }
        }
    }
    Ok(changed)
}
#[cfg(not(windows))]
fn normalize_profile_paths(_: &mut Value) -> Result<bool> {
    Ok(false)
}
fn validate(profile: &Value) -> Result<()> {
    let m = profile
        .as_object()
        .context("profile must be a JSON object")?;
    ensure!(
        m.get("schema_version").and_then(Value::as_u64) == Some(1),
        "profile schema_version must be 1 (integer)"
    );
    ensure!(
        m.get("skill").is_none_or(|v| v.as_str() == Some(SKILL)),
        "skill must be the string {SKILL}"
    );
    let paths = m
        .get("paths")
        .and_then(Value::as_object)
        .context("profile paths must be an object")?;
    for (key, value) in paths {
        ensure!(
            PATH_FIELDS.contains(&key.as_str()),
            "unknown profile path field: {key}"
        );
        ensure!(
            value.is_null()
                || value
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty() && s.trim() == s),
            "paths.{key} must be null or nonempty trimmed text"
        );
    }
    if let Some(wr)=paths.get("work_root").and_then(Value::as_str){
        let p=Path::new(wr);
        ensure!(p.is_absolute(),"paths.work_root must be an absolute path");
        ensure!(!looks_like_item_work_dir(p),
            "paths.work_root must be the shared base work directory (e.g. .../literature-pipeline-work/<Vault>), not a per-item subdirectory");
        ensure_work_outside(p, paths.get("obsidian_vault_root").and_then(Value::as_str))?;
    }
    if let Some(lib) = m.get("zotero_library").filter(|v| !v.is_null()) {
        let lm = lib
            .as_object()
            .context("zotero_library must be an object or null")?;
        ensure!(
            lm.get("type")
                .and_then(Value::as_str)
                .is_some_and(|s| matches!(s, "user" | "group")),
            "zotero_library.type must be user or group"
        );
        ensure!(
            lm.get("id").and_then(Value::as_u64).is_some(),
            "zotero_library.id must be an unsigned 64-bit integer"
        );
        ensure!(
            lm.get("name")
                .is_none_or(|v| v.is_null() || v.as_str().is_some()),
            "zotero_library.name must be string or null"
        );
    }
    if let Some(tpl)=m.get("templates").filter(|v|!v.is_null()){
        let tm=tpl.as_object().context("templates must be an object or null")?;
        for (k,v) in tm{
            ensure!(v.is_null()||v.as_str().is_some_and(|s|!s.trim().is_empty()&&s.trim()==s),
                "templates.{k} must be null or nonempty trimmed text");
        }
    }
    let preferences = m
        .get("preferences")
        .and_then(Value::as_object)
        .context("profile preferences must be an object")?;
    ensure!(
        preferences
            .get("formula_table_enhancement")
            .and_then(Value::as_str)
            .is_some_and(|s| matches!(s, "bundled" | "unasked" | "native" | "ocr")),
        "preferences.formula_table_enhancement must be bundled, unasked, native or ocr"
    );
    ensure!(
        preferences
            .get("arxiv_tex_auto")
            .is_none_or(Value::is_boolean),
        "preferences.arxiv_tex_auto must be boolean"
    );
    ensure!(
        preferences
            .get("transparent_figure")
            .is_none_or(|v| matches!(v.as_str(), Some("preserve_original" | "white"))),
        "preferences.transparent_figure must be preserve_original or white"
    );
    if let Some(provenance) = m.get("provenance") {
        let fields = provenance
            .as_object()
            .context("provenance must be an object")?;
        ensure!(
            fields.get("recorded_by").is_none_or(Value::is_string),
            "provenance.recorded_by must be a string"
        );
        if let Some(notes) = fields.get("notes") {
            for (i, note) in notes
                .as_array()
                .context("provenance.notes must be an array of strings")?
                .iter()
                .enumerate()
            {
                ensure!(note.is_string(), "provenance.notes[{i}] must be a string");
            }
        }
    }
    if let Some(value) = m.get("updated_at").filter(|v| !v.is_null()) {
        let stamp = value
            .as_str()
            .context("updated_at must be a timestamp string or null")?;
        chrono::DateTime::parse_from_rfc3339(stamp)
            .context("updated_at must be an RFC 3339 timestamp string")?;
    }
    Ok(())
}
fn resolve_command_on_path(cmd:&str)->Option<PathBuf>{
    let path_var=std::env::var_os("PATH")?;
    let has_ext=Path::new(cmd).extension().is_some();
    let exts:Vec<String>=if cfg!(windows)&&!has_ext{
        std::env::var("PATHEXT").unwrap_or_else(|_|".COM;.EXE;.BAT;.CMD".to_owned())
            .split(';').filter(|s|!s.trim().is_empty()).map(|s|s.trim().to_owned()).collect()
    }else{vec![String::new()]};
    for dir in std::env::split_paths(&path_var){
        if dir.as_os_str().is_empty(){continue;}
        for ext in &exts{
            let candidate=if ext.is_empty(){dir.join(cmd)}else{dir.join(format!("{cmd}{ext}"))};
            if fs::symlink_metadata(&candidate).is_ok_and(|m|m.is_file()){
                return Some(files::canonical(&candidate).unwrap_or(candidate));
            }
        }
    }
    None
}
fn cli_state(value:&Value)->Value{
    let Some(raw)=value.as_str() else{return json!({"status":"not_configured"});};
    if raw.contains('/')||raw.contains('\\')||raw.contains(':'){
        return path_state(value);
    }
    if let Some(resolved)=resolve_command_on_path(raw){
        json!({"status":"ok","value":raw,"resolved":path_text(&resolved).unwrap_or_else(|_|raw.to_owned()),"kind":"command"})
    }else{
        json!({"status":"command_not_found","value":raw,"kind":"command"})
    }
}
fn path_state(value: &Value) -> Value {
    let Some(raw) = value.as_str() else {
        return json!({"status":"not_configured"});
    };
    let p = Path::new(raw);
    if !p.is_absolute() {
        return json!({"status":"relative_path_rejected","value":raw});
    }
    match fs::symlink_metadata(p) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            json!({"status":"missing","value":raw})
        }
        Err(e) => json!({"status":"unreadable","value":raw,"reason":e.to_string()}),
        Ok(m) => {
            let kind = if m.is_file() {
                "file"
            } else if m.is_dir() {
                "directory"
            } else {
                "other"
            };
            match files::canonical(p) {
                Ok(actual) => {
                    json!({"status":"ok","value":raw,"canonical":path_text(&actual).unwrap_or_else(|_|raw.to_owned()),"kind":kind})
                }
                Err(e) => json!({"status":"unreadable","value":raw,"reason":files::error_text(&e)}),
            }
        }
    }
}
fn work_root_state(value:&Value,vault_root:Option<&str>)->Value{
    let Some(raw)=value.as_str() else{return json!({"status":"not_configured"});};
    let p=Path::new(raw);
    if !p.is_absolute(){return json!({"status":"relative_path_rejected","value":raw});}
    if looks_like_item_work_dir(p){return json!({"status":"item_subdir_rejected","value":raw});}
    if let Some(vr)=vault_root{
        let vp=Path::new(vr);
        if vp.is_absolute() && work_inside_vault(p,vp){
            return json!({"status":"inside_vault_rejected","value":raw});
        }
    }
    match fs::symlink_metadata(p){
        Ok(m) if !m.is_dir()=>json!({"status":"not_directory","value":raw}),
        Ok(_)=>path_state(value),
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{
            let mut ancestor=p.parent();
            while let Some(a)=ancestor{
                match fs::symlink_metadata(a){
                    Ok(m) if m.is_dir()&&!files::is_linked(a,&m)=>return json!({"status":"creatable","value":raw,"existing_ancestor":path_text(a).ok()}),
                    Ok(_)=>return json!({"status":"unwritable_ancestor","value":raw}),
                    Err(e2) if e2.kind()==std::io::ErrorKind::NotFound=>{ancestor=a.parent();}
                    Err(e2)=>return json!({"status":"unreadable","value":raw,"reason":e2.to_string()}),
                }
            }
            json!({"status":"missing","value":raw})
        }
        Err(e)=>json!({"status":"unreadable","value":raw,"reason":e.to_string()}),
    }
}
fn validate_paths(profile:&Value)->Result<Value>{
    let paths=profile["paths"].as_object().context("profile paths")?;
    let vault_root=paths.get("obsidian_vault_root").and_then(Value::as_str);
    let mut rows=Map::new();let mut valid=true;
    for (key,value) in paths{
        let row=if key=="zotero_local_api"{
            let ok=value.as_str().is_some_and(|s|s.starts_with("http://127.0.0.1:")||s.starts_with("http://localhost:"));
            if !ok{valid=false;}
            json!({"status":if ok{"configured"}else{"invalid"},"value":value})
        }else if key=="obsidian_cli"{
            let row=cli_state(value);
            if !matches!(row["status"].as_str(),Some("ok"|"not_configured"|"command_not_found")){valid=false;}
            row
        }else if key=="work_root"{
            let row=work_root_state(value,vault_root);
            if !matches!(row["status"].as_str(),Some("ok"|"creatable"|"not_configured")){valid=false;}
            row
        }else{
            let row=path_state(value);
            if !row["status"].is_null()&&!matches!(row["status"].as_str(),Some("ok"|"not_configured")){valid=false;}
            row
        };
        rows.insert(key.clone(),row);
    }
    Ok(json!({"valid":valid,"paths":rows}))
}
pub fn sha1_hex(data:&[u8])->String{
    let mut msg=data.to_vec();
    let bit_len=(data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len()%64!=56{msg.push(0);}
    msg.extend_from_slice(&bit_len.to_be_bytes());
    let mut h=[0x67452301u32,0xEFCDAB89,0x98BADCFE,0x10325476,0xC3D2E1F0];
    for chunk in msg.chunks_exact(64){
        let mut w=[0u32;80];
        for i in 0..16{
            w[i]=u32::from_be_bytes([chunk[i*4],chunk[i*4+1],chunk[i*4+2],chunk[i*4+3]]);
        }
        for i in 16..80{
            w[i]=(w[i-3]^w[i-8]^w[i-14]^w[i-16]).rotate_left(1);
        }
        let [mut a,mut b,mut c,mut d,mut e]=h;
        for (i,&wt) in w.iter().enumerate(){
            let (f,k)=match i{
                0..=19=>((b&c)|((!b)&d),0x5A827999u32),
                20..=39=>(b^c^d,0x6ED9EBA1u32),
                40..=59=>((b&c)|(b&d)|(c&d),0x8F1BBCDCu32),
                _ =>(b^c^d,0xCA62C1D6u32),
            };
            let temp=a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(wt);
            e=d;d=c;c=b.rotate_left(30);b=a;a=temp;
        }
        h[0]=h[0].wrapping_add(a);h[1]=h[1].wrapping_add(b);h[2]=h[2].wrapping_add(c);
        h[3]=h[3].wrapping_add(d);h[4]=h[4].wrapping_add(e);
    }
    h.iter().map(|v|format!("{v:08x}")).collect()
}
pub(crate) fn title_bucket(title:&str)->String{
    let normalized:String=title.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let digest=sha1_hex(normalized.as_bytes());
    digest[..16].to_owned()
}
fn clean_component(s:&str)->String{
    s.chars().map(|ch|if "<>:\"/\\|?*".contains(ch)||ch.is_control(){'_'}else{ch}).collect()
}
fn has_cjk(s:&str)->bool{
    s.chars().any(|c|('\u{4E00}'..='\u{9FFF}').contains(&c)||('\u{3400}'..='\u{4DBF}').contains(&c))
}
fn extract_year(raw:&str)->Option<String>{
    let b=raw.as_bytes();
    for i in 0..b.len().saturating_sub(3){
        let ok_prev=i==0||!b[i-1].is_ascii_digit();
        let ok_next=i+4==b.len()||!b[i+4].is_ascii_digit();
        if ok_prev&&ok_next&&b[i..i+4].iter().all(u8::is_ascii_digit){
            let s=&raw[i..i+4];
            if matches!(s.as_bytes()[0],b'1'|b'2'){return Some(s.to_owned());}
        }
    }
    None
}
fn creator_marker(c:&Value)->Option<String>{
    if let Some(name)=c["name"].as_str().map(str::trim).filter(|s|!s.is_empty()){
        return Some(name.to_owned());
    }
    let last=c["lastName"].as_str().map(str::trim).unwrap_or("");
    let first=c["firstName"].as_str().map(str::trim).unwrap_or("");
    if !last.is_empty(){
        if has_cjk(last)&&!first.is_empty()&&has_cjk(first){
            return Some(format!("{last}{first}"));
        }
        return Some(last.to_owned());
    }
    if !first.is_empty(){return Some(first.to_owned());}
    None
}
fn author_markers(creators:&Value)->Vec<String>{
    let Some(list)=creators.as_array() else{return vec![];};
    let authors:Vec<String>=list.iter()
        .filter(|c|c["creatorType"]=="author")
        .filter_map(creator_marker)
        .collect();
    if !authors.is_empty(){return authors;}
    list.iter().filter_map(creator_marker).collect()
}
fn first_author_token(creators:&Value)->String{
    author_markers(creators).into_iter().next().unwrap_or_else(||"未知作者".into())
}
fn filename_author_token(creators:&Value)->String{
    let markers=author_markers(creators);
    match markers.as_slice(){
        []=>"未知作者".into(),
        [one]=>one.clone(),
        [one,two]=>format!("{one} and {two}"),
        [first,..]=>format!("{first} et al"),
    }
}
fn truncate_filename(prefix:&str,title:&str,suffix:&str,max_units:usize)->String{
    let fixed_units=prefix.encode_utf16().count()+suffix.encode_utf16().count();
    let budget=max_units.saturating_sub(fixed_units);
    let mut consumed=0usize;
    let mut cut=0usize;
    for (idx,ch) in title.char_indices(){
        let u=ch.len_utf16();
        if consumed+u>budget{break;}
        consumed+=u;
        cut=idx+ch.len_utf8();
    }
    let trimmed=title[..cut].trim_end();
    format!("{prefix}{trimmed}{suffix}")
}
fn confirmed_assets(profile:&Value)->Option<String>{
    let paths=&profile["paths"];
    let vault=Path::new(paths["obsidian_vault_root"].as_str()?);
    let assets=Path::new(paths["assets_resource_dir"].as_str()?);
    let confirmation=&profile["preferences"]["confirmed_asset_location"];
    let identity=crate::vault_publish::directory_identity;
    if identity(Path::new(confirmation["vault"].as_str()?)).ok()?!=identity(vault).ok()? ||
        identity(Path::new(confirmation["directory"].as_str()?)).ok()?!=identity(assets).ok()?{return None;}
    crate::vault_publish::vault_relative_directory(vault,assets).ok()
}

fn note_root_selection(profile:&Value)->Value{
    let paths=&profile["paths"];
    let vault=paths["obsidian_vault_root"].as_str().map(Path::new);
    let resolve=|field:&str|->Option<String>{
        let vault=vault?;
        crate::vault_publish::vault_relative_directory(vault,Path::new(paths[field].as_str()?)).ok()
    };
    let source=resolve("source_note_root");
    let translation=resolve("translation_note_root");
    let distinct=source.as_ref().zip(translation.as_ref()).is_some_and(|(a,b)|{
        let Some(vault)=vault else{return false};
        let identity=|rel:&str|crate::vault_publish::directory_identity(&vault.join(rel)).ok();
        let (Some(a),Some(b))=(identity(a),identity(b))else{return false};
        let assets=paths["assets_resource_dir"].as_str().map(Path::new).and_then(|p|crate::vault_publish::directory_identity(p).ok());
        !a.starts_with(&b)&&!b.starts_with(&a)&&assets.is_none_or(|m|!a.starts_with(&m)&&!b.starts_with(&m))
    });
    json!({"source_relative":source,"translation_relative":translation,"requires_user_confirmation":!distinct,
        "legacy_candidate":paths["literature_root"]})
}
fn validate_note_roots(profile:&Value,check_assets:bool)->Result<()>{
    let paths=&profile["paths"];
    if !paths["source_note_root"].is_null()||!paths["translation_note_root"].is_null(){
        ensure!(note_root_selection(profile)["requires_user_confirmation"]==false,"Both note roots must identify disjoint locations in the same vault outside the media directory");
    }
    if check_assets&&!profile["preferences"]["confirmed_asset_location"].is_null(){
        ensure!(confirmed_assets(profile).is_some(),"Invalid confirmed attachment directory for this vault");
    }
    Ok(())
}
pub(crate) fn edition_root(vault:&Path,role:&str)->Result<String>{
    let loaded=load(None,false)?;
    let p=&loaded["profile"];
    let configured=Path::new(p["paths"]["obsidian_vault_root"].as_str().context("Confirm the edition vault")?);
    ensure!(crate::vault_publish::actual_root(vault)?==crate::vault_publish::actual_root(configured)?,"Edition profile belongs to a different vault");
    let selection=note_root_selection(p);
    ensure!(selection["requires_user_confirmation"]==false,"Confirm both disjoint note roots");
    let field=match role{"source_note"=>"source_relative","translated_note"=>"translation_relative",_=>anyhow::bail!("Unknown edition role")};
    Ok(selection[field].as_str().context("Missing edition root")?.to_owned())
}
fn relative_under_vault(vault_root:Option<&str>,target:Option<&str>,fallback:&str)->String{
    let (Some(v),Some(t))=(vault_root,target) else{return fallback.into();};
    let vp=files::canonical(Path::new(v)).unwrap_or_else(|_|PathBuf::from(v));
    let tp=files::canonical(Path::new(t)).unwrap_or_else(|_|PathBuf::from(t));
    if let Ok(rel)=tp.strip_prefix(&vp){
        let parts:Vec<&str>=rel.components().filter_map(|c|match c{
            std::path::Component::Normal(s)=>s.to_str(),
            _=>None,
        }).collect();
        if !parts.is_empty(){return parts.join("/");}
    }
    fallback.into()
}
fn extract_template_skeleton(template_root:Option<&str>,template_name:Option<&str>,item_type:&str)->Value{
    let (Some(dir),Some(name))=(template_root,template_name) else{return Value::Null;};
    let p=Path::new(dir).join(name);
    if !p.is_file(){return Value::Null;}
    let Ok(raw)=fs::read_to_string(&p) else{return Value::Null;};
    let trimmed_raw=raw.trim_start_matches('\u{feff}').trim_start();
    if trimmed_raw.starts_with("<%*"){
        let type_label=match item_type{
            "journalArticle"=>"期刊论文",
            "thesis"=>"学位论文",
            "conferencePaper"=>"会议论文",
            "preprint"=>"预印本",
            _=>"",
        };
        let mut fm_keys=Vec::new();
        for key in ["类型","年份","关键词"]{
            if raw.contains(&format!("'{key}: "))||raw.contains(&format!("\"{key}: "))||raw.contains(key){
                fm_keys.push(key.to_owned());
            }
        }
        if item_type=="journalArticle"&&(raw.contains("'期刊名: ")||raw.contains("\"期刊名: ")||raw.contains("期刊名")){
            fm_keys.push("期刊名".to_owned());
        }
        let source_type = match item_type {
            "journalArticle" => "Journal Article",
            "thesis" => "Thesis",
            "conferencePaper" => "Conference Paper",
            "preprint" => "Preprint",
            _ => "",
        };
        let mut source_keys = vec!["type", "year", "keywords"];
        if item_type == "journalArticle" { source_keys.push("journal"); }
        return json!({
            "template_file":name,
            "template_kind":"templater_js",
            "source_note":{
                "type_label":source_type,
                "frontmatter_keys":source_keys,
                "format_cues":[
                    "属性键和值用英文；关键词来自原刊或核实的英文元数据。",
                    "只写原文 H1；作者和所属机构照录。",
                    "标题、图表标签及完整题注保留源语言。英文示例：## Abstract、## N References、**Figure N:**"
                ]
            },
            "translated_note":{"type_label":type_label,"frontmatter_keys":fm_keys},
            "type_label":type_label,
            "frontmatter_keys":fm_keys,
            "headings":[
                "## 摘要",
                "## N <正文节>",
                "## N 参考文献",
                "## [Zotero Item](zotero://select/library/items/<KEY>)"
            ],
            "format_cues":[
                "yaml: 仅保留 frontmatter_keys（无作者/标题/DOI/链接/库内参考文献）",
                "header: # 原题\\n中文译名\\n\\n[Name](mailto:addr)${}^{1,\\ast}$; Name2${}^{1,2}$\\n\\n${}^{1}$ 单位1  \\n${}^{2}$ 单位2",
                "citations: <sup>\\[[1](<#^ref-1>)-[5](<#^ref-5>)\\]</sup> 或 [Author (Year)](<#^ref-1>)",
                "figures: ![[<asset_bucket>/figN.png]]\\n**图N：** 题注\\n^fig-N（块内无空行）",
                "sections: 摘要不编号，其后标题逐级连续编号，保留原附录标识；相邻父子标题之间零空行",
                "references: 标题后紧接 Markdown 有序列表，每条以 ^ref-n 结尾，条间零空行",
                "correspondence: 作者行已有同一通讯作者的星号和邮箱时省略重复说明；其他题头元信息用引用块",
                "tables: 简单表用 GFM；多层表头和合并格直接按原跨度生成 Rich Table。无原号只加导航锚",
                "equations: 数学阵列保留完整 TeX。仅原编号式加 \\tag{n}，导航锚用 ^eq-n",
                "footer: ---\\n\\n## [Zotero Item](zotero://select/library/items/<KEY>)"
            ]
        });
    }
    let lines:Vec<&str>=raw.lines().collect();
    let mut fm_keys=Vec::new();
    let mut headings=Vec::new();
    let mut markers=Vec::new();
    let mut i=0usize;
    let mut in_templater=false;
    if lines.first().is_some_and(|l|l.trim()=="---"){
        i=1;
        while i<lines.len(){
            let t=lines[i].trim();
            if t=="---"{i+=1;break;}
            if t.starts_with("<%*"){in_templater=true;}
            if !in_templater&&!t.is_empty()&&!t.starts_with('#')&&!t.starts_with('-'){
                if let Some((k,_))=t.split_once(':'){
                    let k=k.trim();
                    if !k.is_empty()&&!k.contains('<'){fm_keys.push(k.to_owned());}
                }
            }
            if t.ends_with("%>"){in_templater=false;}
            i+=1;
        }
    }
    in_templater=false;
    for l in &lines[i..]{
        let t=l.trim();
        if t.starts_with("<%*"){in_templater=true;}
        if in_templater{
            if t.ends_with("%>"){in_templater=false;}
            continue;
        }
        if t.starts_with("## ")||t.starts_with("### "){
            if headings.len()<24{headings.push(t.to_owned());}
        }else if (t.starts_with("**")||t.starts_with('^'))&&markers.len()<16&&!t.contains("<%"){
            markers.push(t.chars().take(60).collect::<String>());
        }
    }
    json!({"template_file":name,"template_kind":"markdown","frontmatter_keys":fm_keys,"headings":headings,"format_cues":markers})
}
pub fn locate(skill_root:Option<&Path>)->Result<Value>{
    locate_in(skill_root,None)
}
/// Like [`locate`] but resolves `~/.z2o` from an explicit home override.
pub fn locate_in(skill_root:Option<&Path>,home:Option<&Path>)->Result<Value>{
    let state = state_root_from(home.map(Path::to_path_buf))?;
    locate_at(skill_root, &state)
}

fn locate_at(skill_root: Option<&Path>, state: &Path) -> Result<Value> {
    let p = state.join(RELATIVE);
    // Distinguish "absent" (creatable) from "present but unusable" instead of
    // collapsing every metadata error into one writable flag.
    let state_meta = fs::symlink_metadata(state);
    let profile_meta = fs::symlink_metadata(&p);
    // `exists` reports that something is present at the profile path (a file, a
    // directory, or a symlink) so a directory is not mistaken for "no profile".
    let exists = match &profile_meta {
        Ok(_) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => true,
    };
    // A metadata failure is "present but unusable", never "uninitialized": a
    // permission error must not look like a creatable empty state.
    let writable = !p.is_symlink()
        && match &state_meta {
            Ok(m) => m.is_dir() && !files::is_linked(state, m) && fs::read_dir(state).is_ok(),
            Err(e) => {
                e.kind() == std::io::ErrorKind::NotFound
                    && state.parent().is_some_and(|d| d.is_dir())
            }
        };
    let legacy = match self::skill_root(skill_root) {
        Ok(root) => root.join(LEGACY_RELATIVE).is_file(),
        Err(_) => false,
    };
    let status = if profile_meta
        .as_ref()
        .is_ok_and(|m| !m.is_dir() && !m.file_type().is_symlink())
    {
        "configured"
    } else if profile_meta.is_ok() {
        "unusable"
    } else if profile_meta
        .as_ref()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        "uninitialized"
    } else {
        "unusable"
    };
    Ok(json!({"schema_version":1,"status":status,
        "state_root":path_text(state)?,"profile_path":path_text(&p)?,"exists":exists,"writable":writable,
        "state_root_absent":state_meta.as_ref().is_err_and(|e|e.kind()==std::io::ErrorKind::NotFound),
        "legacy_profile_present":legacy,
        "scope":"user_state","generic_user_directory_used":false}))
}
pub fn stage_workspace(project: &Path, run: &str, existing: Option<&Path>) -> Result<Value> {
    stage_workspace_paths(project, run, existing, None)
}

fn paper_stage_relative(run: &str, year: &str, author: &str, bucket: &str) -> Result<PathBuf> {
    let year = extract_year(year).unwrap_or_else(|| "无年份".into());
    let author = if author.trim().is_empty() { "未知作者" } else { author };
    let safe_component = |value: &str| {
        !value.is_empty() && !value.ends_with([' ', '.']) && clean_component(value) == value
            && !matches!(value.split('.').next().unwrap_or("").to_ascii_uppercase().as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "COM1" | "COM2" | "COM3" | "COM4" |
                "COM5" | "COM6" | "COM7" | "COM8" | "COM9" | "LPT1" | "LPT2" |
                "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9")
    };
    ensure!(safe_component(author) && safe_component(bucket), "Invalid attachment workspace component");
    Ok(PathBuf::from(year).join(author).join(bucket).join(run))
}

pub fn create_paper_stage_workspace(project: &Path, run: &str, year: &str, author: &str, bucket: &str) -> Result<Value> {
    let relative = paper_stage_relative(run, year, author, bucket)?;
    let paths = stage_workspace_paths(project, run, None, Some(&relative))?;
    let work = crate::path(&paths["work_dir"])?;
    let parent = work.parent().context("Stage workspace parent")?;
    reject_stage_links(parent)?;
    fs::create_dir_all(parent)?;
    reject_stage_links(parent)?;
    fs::create_dir(&work).with_context(|| format!("Create paper workspace {}", work.display()))?;
    stage_workspace(project, run, Some(&work))
}

pub(crate) fn prepare_stage_workspace(project: &Path, run: &str, year: &str, author: &str, bucket: &str,
    intent: &Value) -> Result<(Value, crate::check_write::TargetLock)> {
    let relative = paper_stage_relative(run, year, author, bucket)?;
    let paths = stage_workspace_paths(project, run, None, Some(&relative))?;
    let work = crate::path(&paths["work_dir"])?;
    let parent = work.parent().context("Stage workspace parent")?;
    reject_stage_links(parent)?;
    fs::create_dir_all(parent)?;
    reject_stage_links(parent)?;
    let lock = crate::check_write::lock_target(&work)?;
    let identity = "prepare-intent.json";
    if !work.try_exists()? {
        let temp = tempfile::Builder::new().prefix(".prepare-").tempdir_in(parent)?;
        pipeline::publish(&temp.path().join(identity), &serde_json::to_vec(intent)?)?;
        fs::rename(temp.path(), &work).context("Install bound paper workspace")?;
    }
    let workspace = stage_workspace(project, run, Some(&work))?;
    let record = work.join(identity);
    reject_stage_links(&record)?;
    ensure!(pipeline::read_json(&record)? == *intent, "This run ID already belongs to a different preparation");
    Ok((workspace, lock))
}

fn stage_workspace_paths(project: &Path, run: &str, existing: Option<&Path>, name: Option<&Path>) -> Result<Value> {
    ensure!(!run.is_empty() && run.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "Invalid stage run identifier");
    reject_stage_links(project)?;
    let project = files::canonical(project)?;
    ensure!(project.is_dir(), "Project root must be a directory");
    let base = project.join(".z2o_work");
    check_stage_directory(&base)?;
    let profile = load(None, false)?;
    let vault = profile["profile"]["paths"]["obsidian_vault_root"].as_str();
    let work = if let Some(existing) = existing {
        reject_stage_links(existing)?;
        check_stage_directory(existing)?;
        let existing = files::canonical(existing)?;
        let base = files::canonical(&base)?;
        let relative = existing.strip_prefix(&base).context("WorkDir must be inside .z2o_work")?;
        ensure!(existing.is_dir() && matches!(relative.components().count(), 1 | 4),
            "WorkDir must be a run directory beneath the project .z2o_work");
        existing
    } else {
        base.join(name.unwrap_or_else(|| Path::new(run)))
    };
    reject_stage_links(&work)?;
    ensure_work_outside(&work, vault)?;
    crate::pipeline::ensure_outside_vault(&work.join("work"))?;
    let receipts = work.join("work").join("stage-runs").join(run);
    for directory in [&work, &work.join("work"), &work.join("work").join("stage-runs"), &receipts] {
        check_stage_directory(directory)?;
    }
    Ok(json!({"work_dir":path_text(&work)?,"stage_dir":path_text(&receipts)?}))
}

fn reject_stage_links(path: &Path) -> Result<()> {
    let absolute = std::path::absolute(path)?;
    for component in absolute.ancestors() {
        match fs::symlink_metadata(component) {
            Ok(metadata) => ensure!(!files::is_linked(component, &metadata),
                "Linked stage path: {}", component.display()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn check_stage_directory(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => ensure!(metadata.is_dir() && !files::is_linked(path, &metadata),
            "Unsafe stage directory: {}", path.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

/// Drop only generated page previews named in this run's recorded layout.
pub fn clean_stage_pages(project: &Path, run: &str, layout: &Path, apply: bool) -> Result<Value> {
    let relative = Path::new(run);
    ensure!(matches!(relative.components().count(), 1 | 4)
        && relative.components().all(|part| matches!(part, std::path::Component::Normal(_))),
        "Select a workspace relative to .z2o_work");
    let requested = project.join(".z2o_work").join(relative);
    stage_workspace(project, "clean-pages", Some(&requested))?;
    let root = files::canonical(&requested)?;
    let evidence = root.join("evidence").join("pdf-layout");
    reject_stage_links(&evidence)?;
    let evidence = files::canonical(&evidence)?;
    ensure!(evidence.starts_with(&root), "Layout evidence escaped the stage workspace");
    reject_stage_links(layout)?;
    let layout = files::canonical(layout)?;
    ensure!(layout.starts_with(&evidence)
        && layout.file_name().is_some_and(|name| name == "visual-review-regions.json"),
        "Select this run's visual-review-regions.json");
    let directories = layout.parent().context("Layout directory")?;
    let manifest = pipeline::read_json(&layout)?;
    let rendered = manifest["rendered_pages"].as_array().context("Rendered page inventory")?;
    if rendered.is_empty() {
        return Ok(json!({"status":if apply {"removed"} else {"dry_run"}, "pages":[]}));
    }
    let page_dir = directories.join("pages");
    reject_stage_links(&page_dir)?;
    check_stage_directory(&page_dir)?;
    let pages = match fs::canonicalize(&page_dir) {
        Ok(_) => files::canonical(&page_dir)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(json!({"status":if apply {"removed"} else {"dry_run"}, "pages":[]}));
        }
        Err(error) => return Err(error.into()),
    };
    ensure!(pages.starts_with(&root) && pages.parent() == Some(directories),
        "Page directory escaped its layout evidence");
    let mut targets = Vec::new();
    for row in rendered {
        let path = crate::path(&row["path"])?;
        reject_stage_links(&path)?;
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        ensure!(metadata.is_file() && !files::is_linked(&path, &metadata), "Unsafe page path");
        let path = files::canonical(&path)?;
        ensure!(path.parent() == Some(pages.as_path()), "Page path escaped its layout evidence");
        let binding = crate::check_ledger::bind_file(&path)?;
        ensure!(binding["sha256"] == row["sha256"], "Page preview was modified");
        targets.push((path, binding));
    }
    if apply {
        for (path, binding) in &targets {
            reject_stage_links(path)?;
            ensure!(crate::check_ledger::bind_file(path)? == *binding, "Page changed before cleanup");
            fs::remove_file(path)?;
        }
    }
    Ok(json!({"status":if apply {"removed"} else {"dry_run"},
        "pages":targets.into_iter().map(|(_, binding)| binding).collect::<Vec<_>>() }))
}

pub fn load(skill_root:Option<&Path>,verify_paths:bool)->Result<Value>{
    load_in(skill_root,verify_paths,None)
}
/// Like [`load`] but resolves `~/.z2o` from an explicit home override.
pub fn load_in(
    skill_root: Option<&Path>,
    verify_paths: bool,
    home: Option<&Path>,
) -> Result<Value> {
    // Reading never migrates: migration is its own write operation, invoked by
    // the installer and the bootstrap script. A read of an uninitialized state
    // must have no filesystem side effects.
    let state = state_root_from(home.map(Path::to_path_buf))?;
    let loc = locate_at(skill_root, &state)?;
    let p = state.join(RELATIVE);
    let ocr_bundled = crate::ocr_backend::bundled_status();
    let meta = match fs::symlink_metadata(&p) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let profile = defaults();
            return Ok(
                json!({"schema_version":1,"status":"uninitialized","profile":profile,
            "profile_path":loc["profile_path"],"legacy_profile_present":loc["legacy_profile_present"],
            "onboarding_pending":false,"ocr_bundled_status":ocr_bundled,
            "generic_user_directory_used":false}),
            );
        }
        Err(e) => {
            return Err(e).with_context(|| {
                format!(
                    "Cannot inspect the profile at {}",
                    files::public_path(&p).display()
                )
            });
        }
    };
    if meta.file_type().is_symlink() {
        bail!(
            "profile path is a symbolic link; refusing to read: {}",
            files::public_path(&p).display()
        );
    }
    check_write::no_link(&p)?;
    ensure!(
        fs::metadata(&p)?.len() <= MAX_BYTES,
        "profile exceeds size budget"
    );
    let (raw, b) = files::read_bound(&p)?;
    ensure!(raw.len() as u64 <= MAX_BYTES, "profile exceeds size budget");
    let mut profile = crate::parse_json(std::str::from_utf8(&raw)?.trim_start_matches('\u{feff}'))?;
    normalize_profile_paths(&mut profile)?;
    validate(&profile)?;
    let defaults = defaults();
    for (k, v) in defaults.as_object().unwrap() {
        if k != "updated_at" && profile.get(k).is_none() {
            profile[k] = v.clone();
        }
    }
    let validation = if verify_paths {
        validate_paths(&profile)?
    } else {
        json!({"valid":null,"paths":{}})
    };
    Ok(
        json!({"schema_version":1,"status":if validation["valid"]==false{"stale_paths"}else{"configured"},
        "profile":profile,"profile_binding":b,"profile_path":loc["profile_path"],
        "validation":validation,"onboarding_pending":false,"ocr_bundled_status":ocr_bundled,
        "next_step":"Reuse the recorded paths; do not search again unless a recorded path is missing or the user changes it.",
        "generic_user_directory_used":false}),
    )
}
pub fn save(profile:Value,skill_root:Option<&Path>)->Result<Value>{
    save_in(profile,skill_root,None)
}
/// Like [`save`] but resolves `~/.z2o` from an explicit home override.
pub fn save_in(
    mut profile: Value,
    _skill_root: Option<&Path>,
    home: Option<&Path>,
) -> Result<Value> {
    normalize_profile_paths(&mut profile)?;
    validate(&profile)?;
    let state = state_root_from(home.map(Path::to_path_buf))?;
    validate_note_roots(&profile,true)?;
    let p = check_write::ensure_state_path(&state)?.join(RELATIVE);
    let _lock = check_write::lock_target(&p)?;
    profile["updated_at"] = json!(chrono::Utc::now().to_rfc3339());
    let mut bytes = serde_json::to_vec_pretty(&profile)?;
    bytes.push(b'\n');
    ensure!(
        bytes.len() as u64 <= MAX_BYTES,
        "profile exceeds size budget"
    );
    validate(&profile)?;
    pipeline::publish_replace(&p, &bytes)?;
    let (raw, b) = files::read_bound(&p)?;
    ensure!(
        raw == bytes && b["sha256"] == files::digest(&bytes),
        "profile readback mismatch"
    );
    let saved = crate::parse_json(std::str::from_utf8(&raw)?)?;
    Ok(
        json!({"schema_version":1,"status":"saved","profile":saved,"profile_binding":b,
        "profile_path":path_text(&p)?,"scope":"user_state","generic_user_directory_used":false}),
    )
}
pub fn patch(patch: Value, skill_root: Option<&Path>) -> Result<Value> {
    patch_in(patch, skill_root, None)
}
/// Like [`patch`] but resolves `~/.z2o` from an explicit home override.
pub fn patch_in(patch: Value, _skill_root: Option<&Path>, home: Option<&Path>) -> Result<Value> {
    ensure!(patch.is_object(), "profile patch must be an object");
    let state = state_root_from(home.map(Path::to_path_buf))?;
    let p = check_write::ensure_state_path(&state)?.join(RELATIVE);
    // Hold the lock across read-merge-write so concurrent patches cannot drop
    // one another's keys.
    let _lock = check_write::lock_target(&p)?;
    let current = match fs::symlink_metadata(&p) {
        Ok(m) => {
            ensure!(
                !m.is_dir(),
                "profile path is a directory: {}",
                files::public_path(&p).display()
            );
            check_write::no_link(&p)?;
            let (raw, _) = files::read_bound(&p)?;
            ensure!(raw.len() as u64 <= MAX_BYTES, "profile exceeds size budget");
            let mut v =
                crate::parse_json(std::str::from_utf8(&raw)?.trim_start_matches('\u{feff}'))?;
            validate(&v)?;
            for (k, d) in defaults().as_object().unwrap() {
                if k != "updated_at" && v.get(k).is_none() {
                    v[k] = d.clone();
                }
            }
            v
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => defaults(),
        Err(e) => return Err(e.into()),
    };
    let mut merged = current;
    merge(&mut merged, &patch);
    normalize_profile_paths(&mut merged)?;
    validate(&merged)?;
    let check_assets=["obsidian_vault_root","assets_resource_dir"].iter().any(|k|patch["paths"].get(*k).is_some())
        ||patch.pointer("/preferences/confirmed_asset_location").is_some();
    if check_assets||["source_note_root","translation_note_root"].iter().any(|k|patch["paths"].get(*k).is_some()){
        validate_note_roots(&merged,check_assets)?;
    }
    merged["updated_at"] = json!(chrono::Utc::now().to_rfc3339());
    let mut bytes = serde_json::to_vec_pretty(&merged)?;
    bytes.push(b'\n');
    ensure!(
        bytes.len() as u64 <= MAX_BYTES,
        "profile exceeds size budget"
    );
    validate(&merged)?;
    let _ = check_write::no_link(&p).or_else(|e| if p.exists() { Err(e) } else { Ok(()) })?;
    pipeline::publish_replace(&p, &bytes)?;
    let (raw, b) = files::read_bound(&p)?;
    ensure!(
        raw == bytes && b["sha256"] == files::digest(&bytes),
        "profile readback mismatch"
    );
    let saved = crate::parse_json(std::str::from_utf8(&raw)?)?;
    Ok(
        json!({"schema_version":1,"status":"saved","profile":saved,"profile_binding":b,
        "profile_path":path_text(&p)?,"scope":"user_state","generic_user_directory_used":false}),
    )
}
pub fn arxiv_tex_enabled(profile: Option<&Value>) -> bool {
    profile
        .and_then(|p| p["preferences"]["arxiv_tex_auto"].as_bool())
        .unwrap_or(true)
}
pub fn formula_table_mode(profile: Option<&Value>) -> &str {
    profile
        .and_then(|p| p["preferences"]["formula_table_enhancement"].as_str())
        .unwrap_or("bundled")
}
pub fn ensure_profile_binding(profile: &Value) -> Result<()> {
    validate(profile).map_err(|e| anyhow!("invalid persisted profile: {e:#}"))
}
fn slugify_item_dir(title: &str, key: &str) -> String {
    let mut words = Vec::new();
    let mut cur = String::new();
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            cur.push(ch.to_ascii_lowercase());
        } else if !cur.is_empty() {
            words.push(std::mem::take(&mut cur));
            if words.len() >= 6 {
                break;
            }
        }
    }
    if !cur.is_empty() && words.len() < 6 {
        words.push(cur);
    }
    let mut slug = words.join("-");
    if slug.len() > 48 {
        slug.truncate(48);
        slug = slug.trim_end_matches('-').to_owned();
    }
    if slug.is_empty() {
        format!("item-{key}")
    } else {
        format!("{slug}-{key}")
    }
}
fn readable_file(p: &Path) -> bool {
    if !p.is_file() {
        return false;
    }
    match fs::File::open(p) {
        Ok(mut f) => {
            let mut probe = [0u8; 1];
            f.read(&mut probe).is_ok()
        }
        Err(_) => false,
    }
}
fn readable_dir(p: &Path) -> bool {
    p.is_dir() && fs::read_dir(p).is_ok()
}
fn list_templates(template_root: Option<&str>) -> Vec<String> {
    let Some(dir) = template_root.map(Path::new).filter(|p| readable_dir(p)) else {
        return vec![];
    };
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if readable_file(&p)
                && p.extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
            {
                if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                    out.push(name.to_owned());
                }
            }
        }
    }
    out.sort();
    out
}
fn canonical_dir(raw:Option<&str>)->Option<PathBuf>{
    let raw=raw?.trim();
    if raw.is_empty(){return None;}
    let p=Path::new(raw);
    if !readable_dir(p){return None;}
    files::canonical(p).ok()
}
fn is_glossary(name:&str)->bool{name.eq_ignore_ascii_case("glossary.md")}
fn md_templates(dir:&Path,exclude:Option<&Path>)->Vec<String>{
    let exclude_canon=exclude.and_then(|p|files::canonical(p).ok());
    // If the root itself cannot be canonicalized, we cannot prove any candidate
    // lives directly inside it, so return no templates. This keeps enumeration
    // consistent with is_eligible_template (which also rejects on a failed root
    // canonicalization) instead of letting a candidate slip through.
    let Ok(dir_canon)=files::canonical(dir) else{return Vec::new();};
    let mut out=Vec::new();
    if let Ok(rd)=fs::read_dir(dir){
        for e in rd.flatten(){
            let p=e.path();
            if readable_file(&p)&&p.extension().and_then(|s|s.to_str()).is_some_and(|ext|ext.eq_ignore_ascii_case("md")){
                if let Some(name)=p.file_name().and_then(|s|s.to_str()){
                    if is_glossary(name){continue;}
                    // The resolved file must live directly in this root: its
                    // canonical parent must equal the canonical root. This
                    // rejects symlinks/junctions that point outside the root,
                    // matching is_eligible_template's rule for mapped files.
                    let p_canon=match files::canonical(&p){Ok(c)=>c,Err(_)=>continue};
                    if p_canon.parent()!=Some(dir_canon.as_path()){continue;}
                    // Exclude the file actually selected as the glossary, even if
                    // it is not named glossary.md (e.g. an explicit terms.md path).
                    if let Some(ref ex)=exclude_canon{
                        if &p_canon==ex{continue;}
                    }
                    out.push(name.to_owned());
                }
            }
        }
    }
    out.sort();
    out
}
/// Read-only resolution of the template/glossary selection. It never creates
/// files and never writes the profile; callers persist a confirmed choice with
/// `patch`. A unique, verified combination is returned as selected so the
/// first-run prompt can be skipped entirely.
fn config_selection(profile:&Value,item_type:Option<&str>,matched_tpl:Option<&str>,available:Option<&[String]>)->Value{
    let paths=&profile["paths"];
    let explicit_tpl=paths["template_root"].as_str();
    let explicit_glossary=paths["glossary_path"].as_str();
    let lit=paths["literature_root"].as_str();
    let vault=paths["obsidian_vault_root"].as_str();
    let mut roots:Vec<(PathBuf,String,String)>=Vec::new();
    let mut explicit_invalid:Option<Value>=None;
    if let Some(raw)=explicit_tpl.filter(|s|!s.trim().is_empty()){
        match canonical_dir(Some(raw)){
            Some(canonical)=>roots.push((canonical,raw.to_owned(),"explicit_template_root".into())),
            None=>explicit_invalid=Some(json!({"field":"paths.template_root","value":raw,"reason":"configured path is not a readable directory"})),
        }
    }
    for (base,label) in [(lit,"literature_root"),(vault,"vault_root")]{
        let Some(base)=base.filter(|s|!s.trim().is_empty()) else{continue;};
        let mut candidate=Path::new(base).join("template");
        if !readable_dir(&candidate){continue;}
        let Ok(canonical)=files::canonical(&candidate) else{continue;};
        if roots.iter().any(|r|r.0==canonical){continue;}
        candidate=canonical.clone();
        roots.push((canonical,path_text(&candidate).unwrap_or_else(|_|base.to_owned()),label.into()));
    }
    let explicit_valid=explicit_invalid.is_none()&&explicit_tpl.is_some_and(|s|!s.trim().is_empty());
    let chosen=if explicit_valid{roots.first().cloned()}else if roots.len()==1{roots.first().cloned()}else{None};
    let mut checked:Vec<Value>=Vec::new();
    for (canonical,display,source) in &roots{
        checked.push(json!({"role":"template_root","path":display,"canonical":path_text(canonical).ok(),"source":source,"exists":true}));
    }
    if let Some(invalid)=&explicit_invalid{checked.push(json!({"role":"template_root","invalid":invalid}));}
    // The file that will serve as the glossary must never be treated as a
    // template. Resolve the effective glossary path first (explicit path, else
    // the auto-discovered glossary.md in the chosen root / literature root), and
    // exclude that exact file from template enumeration and eligibility. This
    // prevents the case where an auto-selected glossary.md and a same-directory
    // terms.md would otherwise let one real file serve two roles.
    let glossary_exclude:Option<PathBuf>=explicit_glossary
        .filter(|s|!s.trim().is_empty())
        .map(PathBuf::from)
        .filter(|p|readable_file(p))
        .or_else(||chosen.as_ref().and_then(|(root,_,_)|{
            let p=root.join("glossary.md");
            if readable_file(&p){return Some(p);}
            let alt=lit.map(|l|Path::new(l).join("template").join("glossary.md"));
            alt.filter(|p|readable_file(p))
        }));
    // The eligible-template list for the chosen root. When the caller supplies a
    // precomputed list (preflight enumerates once and reuses it for both the
    // top-level output and the item-type selection), use it verbatim so a single
    // preflight never enumerates twice. Otherwise enumerate here (unit tests and
    // other read-only callers). All template branches and the mapping branches
    // below resolve against this one list, so the selected file is always a
    // member of the reported candidates.
    let root_md:Vec<String>=match available{
        Some(list)=>list.to_vec(),
        None=>chosen.as_ref().map(|(root,_,_)|md_templates(root,glossary_exclude.as_deref())).unwrap_or_default(),
    };
    let in_root_md=|name:&str|root_md.iter().any(|n|n==name);
    // A mapped template counts as existing only when it is a member of the same
    // filtered candidate list, so the mapping branches can never select a file
    // that is absent from the reported available_templates.
    let mapped:Vec<Value>=chosen.as_ref().map(|(root,_,_)|{
        let mut out=Vec::new();
        if let Some(obj)=profile["templates"].as_object(){
            for (ty,name) in obj{
                let Some(name)=name.as_str().map(str::trim).filter(|s|!s.is_empty()) else{continue;};
                if is_glossary(name){continue;}
                let p=root.join(name);
                out.push(json!({"item_type":ty,"file":name,"path":path_text(&p).ok(),"exists":in_root_md(name)}));
            }
        }
        out
    }).unwrap_or_default();
    let mapped_existing=mapped.iter().any(|m|m["exists"]==true);
    let template=match (chosen.as_ref(),item_type) {
        (None,_)=>None,
        (Some((root,_,_)),Some(_))=>{
            if let Some(name)=matched_tpl.filter(|n|!n.trim().is_empty()){
                let p=root.join(name);
                if in_root_md(name){
                    Some(json!({"file":name,"path":path_text(&p).ok(),"source":"type_mapping","exists":true}))
                }else if root_md.len()==1{
                    let p=root.join(&root_md[0]);
                    Some(json!({"file":root_md[0],"path":path_text(&p).ok(),"source":"unique_template_in_root","exists":true}))
                }else{
                    Some(json!({"file":Value::Null,"source":"unresolved","exists":false,"available_templates":root_md,"mapped":mapped.clone()}))
                }
            }else if root_md.len()==1{
                let p=root.join(&root_md[0]);
                Some(json!({"file":root_md[0],"path":path_text(&p).ok(),"source":"unique_template_in_root","exists":true}))
            }else{
                Some(json!({"file":Value::Null,"source":"unresolved","exists":false,"available_templates":root_md,"mapped":mapped.clone()}))
            }
        }
        (Some((_root,_,_)),None)=>{
            if let Some(first)=mapped.iter().find(|m|m["exists"]==true).and_then(|m|m["file"].as_str()){
                Some(json!({"file":Value::Null,"source":"profile_type_mapping","exists":true,"representative":first,"mapped":mapped.clone()}))
            }else if !root_md.is_empty(){
                Some(json!({"file":Value::Null,"source":"templates_for_item_type","exists":true,"available_templates":root_md,"mapped":mapped.clone()}))
            }else{
                Some(json!({"file":Value::Null,"source":"unresolved","exists":false,"available_templates":root_md,"mapped":mapped.clone()}))
            }
        }
    };
    let mut glossary_invalid:Option<Value>=None;
    let glossary=match explicit_glossary.filter(|s|!s.trim().is_empty()){
        Some(raw)=>{
            let p=Path::new(raw);
            if readable_file(p){Some(json!({"path":raw,"source":"explicit_glossary_path","exists":true}))}
            else{
                let item=json!({"role":"glossary_path","path":raw,"source":"explicit_glossary_path","exists":p.exists(),"readable":false,
                    "reason":"configured path is not a readable file"});
                checked.push(item.clone());
                glossary_invalid=Some(item);
                None
            }
        }
        None=>chosen.as_ref().and_then(|(root,_,_)|{
            let p=root.join("glossary.md");
            if readable_file(&p){return Some(json!({"path":path_text(&p).ok(),"source":"template_root","exists":true}));}
            let alt=lit.map(|l|Path::new(l).join("template").join("glossary.md"));
            if let Some(alt)=alt.filter(|p|readable_file(p)){return Some(json!({"path":path_text(&alt).ok(),"source":"literature_root","exists":true}));}
            None
        }),
    };
    let status=if explicit_invalid.is_some()||glossary_invalid.is_some(){"invalid_configuration"}
        else if roots.is_empty(){"not_configured"}
        else if !explicit_valid&&roots.len()>1{"ambiguous"}
        else if chosen.is_none(){"ambiguous"}
        else if template.as_ref().is_some_and(|t|t["exists"]!=true){"template_missing"}
        else if glossary.is_none(){"glossary_missing"}
        else{"selected"};
    let reason=match status{
        "selected"=>match item_type{
            Some(ty)=>format!("verified template root and glossary; item type {ty} maps to {}",
                template.as_ref().and_then(|t|t["file"].as_str()).unwrap_or("template")),
            None=>{
                let usable=if mapped_existing{mapped.iter().filter(|m|m["exists"]==true).count()}
                    else{root_md.len()};
                format!("verified template root and glossary; {usable} usable type template(s) available")
            },
        },
        "invalid_configuration"=>if glossary_invalid.is_some(){
            "the configured glossary_path is not a readable file; list the discovered candidates and ask once".to_owned()
        }else{
            "the configured template_root is not a readable directory; list the discovered candidates and ask once".to_owned()
        },
        "not_configured"=>"no configured or discoverable template directory under the known vault".to_owned(),
        "ambiguous"=>"more than one candidate template directory; ask once with the listed candidates".to_owned(),
        "template_missing"=>"template directory resolved but no readable Markdown template matches this item type".to_owned(),
        "glossary_missing"=>"template directory resolved but glossary.md is missing or unreadable".to_owned(),
        _=>"template selection unresolved".to_owned(),
    };
    json!({"schema_version":1,"status":status,"requires_user_confirmation":status!="selected",
        "reason":reason,"item_type":item_type,"matched_template":matched_tpl,
        "template_root":chosen.as_ref().map(|c|c.1.clone()),
        "template_root_canonical":chosen.as_ref().and_then(|c|path_text(&c.0).ok()),
        "template":template,"glossary":glossary,"glossary_invalid":glossary_invalid,"templates":mapped,
        "glossary_exclude":glossary_exclude.as_ref().and_then(|p|path_text(p).ok()),
        "available_templates":root_md,
        "candidates":roots.iter().map(|(c,d,s)|json!({"path":d,"canonical":path_text(c).ok(),"source":s})).collect::<Vec<_>>(),
        "checked":checked})
}
pub fn preflight(skill_root:Option<&Path>,query:Option<&str>,item_key:Option<&str>,storage_override:Option<&Path>,create_work_dirs:bool)->Result<Value>{
    preflight_in(skill_root,query,item_key,storage_override,create_work_dirs,None)
}
/// Like [`preflight`] but resolves `~/.z2o` from an explicit home override.
fn discover_zotero_storage(home: Option<&Path>) -> Option<PathBuf> {
    let user = home.map(Path::to_path_buf).or_else(|| {
        let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        std::env::var_os(variable).filter(|value| !value.is_empty()).map(PathBuf::from)
    })?;
    let profiles = if cfg!(windows) {
        let app_data = if home.is_none() {
            std::env::var_os("APPDATA").filter(|value| !value.is_empty()).map(PathBuf::from)
        } else { None };
        app_data.unwrap_or_else(|| user.join("AppData").join("Roaming")).join("Zotero").join("Zotero")
    } else if cfg!(target_os = "macos") {
        user.join("Library").join("Application Support").join("Zotero")
    } else {
        user.join(".zotero").join("zotero")
    };
    let config = fs::read_to_string(profiles.join("profiles.ini")).ok();
    if let Some(config) = config {
        let mut candidates = Vec::new();
        for section in config.split('[') {
            if !section.starts_with("Profile") {
                continue;
            }
            let values: std::collections::BTreeMap<_, _> = section.lines().filter_map(|s| s.trim().split_once('=')).collect();
            if let Some(location) = values.get("Path") {
                let location = if values.get("IsRelative") == Some(&"1") {
                    profiles.join(*location)
                } else {
                    PathBuf::from(*location)
                };
                candidates.push((values.get("Default") == Some(&"1"), location));
            }
        }
        let preferred: Vec<_> = candidates.iter().filter(|(default, _)| *default).collect();
        let location = match (preferred.as_slice(), candidates.as_slice()) {
            ([(_, location)], _) | ([], [(_, location)]) => location,
            ([], []) => return user.join("Zotero").join("storage").is_dir()
                .then(|| user.join("Zotero").join("storage")),
            _ => return None,
        };
        let prefs = fs::read_to_string(location.join("prefs.js")).unwrap_or_default();
        if prefs.lines().any(|line| line.trim() == r#"user_pref("extensions.zotero.useDataDir", true);"#) {
            let raw = prefs.lines().find_map(|line| {
                line.trim().strip_prefix(r#"user_pref("extensions.zotero.dataDir", "#)?.strip_suffix(");")
            })?;
            let custom = serde_json::from_str::<String>(raw).ok().map(PathBuf::from)?;
            let storage = custom.join("storage");
            return (custom.is_absolute() && storage.is_dir()).then_some(storage);
        }
    }
    let standard = user.join("Zotero").join("storage");
    standard.is_dir().then_some(standard)
}

pub fn preflight_in(skill_root:Option<&Path>,query:Option<&str>,item_key:Option<&str>,storage_override:Option<&Path>,create_work_dirs:bool,home:Option<&Path>)->Result<Value>{
    let loaded=load_in(skill_root,true,home)?;
    let profile=&loaded["profile"];
    let api_url=profile["paths"]["zotero_local_api"].as_str().unwrap_or("http://127.0.0.1:23119/api");
    let zotero_probe=zotero_local::probe_api(api_url);
    // Enumerate the chosen root's eligible templates exactly once for this whole
    // preflight, then hand the very same list to every config_selection call
    // (base + item-type). This guarantees the top-level available_templates and
    // the nested candidate list can never disagree, and the mapping branches
    // resolve against the same list.
    let base_selection=config_selection(profile,None,None,None);
    let available_templates:Vec<String>=match base_selection["available_templates"].as_array(){
        Some(list)=>list.iter().filter_map(|v|v.as_str().map(str::to_owned)).collect(),
        None=>list_templates(profile["paths"]["template_root"].as_str()),
    };
    let available_slice:Option<&[String]>=Some(&available_templates);
    let lib_obj=profile.get("zotero_library").filter(|v|v.is_object())
        .or_else(||zotero_probe.get("library").filter(|v|v.is_object()));
    let lib_type=lib_obj.and_then(|v|v["type"].as_str()).unwrap_or("user");
    let lib_id=lib_obj.and_then(|v|v["id"].as_u64()).unwrap_or(0);
    let storage_owned=profile["paths"]["zotero_storage_dir"].as_str().map(PathBuf::from)
        .or_else(|| profile["paths"]["zotero_data_dir"].as_str().map(|p| Path::new(p).join("storage")))
        .or_else(|| if storage_override.is_none() { discover_zotero_storage(home) } else { None });
    let storage=storage_override.or(storage_owned.as_deref()).filter(|p|p.is_dir());
    let work_root=profile["paths"]["work_root"].as_str();
    let vault_root=profile["paths"]["obsidian_vault_root"].as_str();
    let lit_rel=relative_under_vault(vault_root,profile["paths"]["literature_root"].as_str(),"文献");
    let assets_rel=confirmed_assets(profile);
    let note_roots=note_root_selection(profile);
    let asset_selection=json!({"assets_relative":assets_rel,"requires_user_confirmation":assets_rel.is_none()});
    let mut selected_key=item_key.map(|s|s.trim().to_owned()).filter(|s|!s.is_empty());
    let mut search_summary=Value::Null;
    if zotero_probe["reachable"]==true{
        if let Ok(addr)=zotero_local::parse_loopback_api_addr(api_url){
            if selected_key.is_none(){
                if let Some(q)=query.map(str::trim).filter(|s|!s.is_empty()){
                    match zotero_local::search_items_at(addr,lib_type,lib_id,zotero_local::SearchOptions{
                        query:q,qmode:"titleCreatorYear",item_type:None,top_only:true,limit:5,start:0,
                    }){
                        Ok(res)=>{
                            let hits:Vec<Value>=res["items"].as_array().into_iter().flatten().map(|it|json!({
                                "key":it["key"],"itemType":it["data"]["itemType"],"title":it["data"]["title"],
                                "date":it["data"]["date"],"collections":it["data"]["collections"],
                            })).collect();
                            if hits.len() == 1 {
                                selected_key = hits[0]["key"].as_str().map(str::to_owned);
                            }
                            search_summary = json!({"returned_count":res["returned_count"],"total_results":res["total_results"],"hits":hits});
                        }
                        Err(e) => {
                            search_summary = json!({"error":files::error_text(&e)});
                        }
                    }
                }
            }
            if let Some(key)=selected_key.as_deref(){
                let inspected=zotero_local::inspect_item_at(addr,lib_type,lib_id,key,storage,&json!({}),|_,_,_|{});
                match inspected{
                    Ok(rep)=>{
                        let data=&rep["raw"]["data"];
                        let title=data["title"].as_str().unwrap_or("");
                        let item_type=data["itemType"].as_str().unwrap_or("");
                        let suggested_dir=work_root.map(|wr|path_text(&Path::new(wr).join(slugify_item_dir(title,key))).unwrap_or_default());
                        let arxiv_id=crate::tex_source::detect_arxiv_id(&rep["raw"],None);
                        let matched_tpl=profile["templates"].as_object().and_then(|m|m.get(item_type).and_then(Value::as_str).map(str::to_owned));
                        let selection=config_selection(profile,Some(item_type),matched_tpl.as_deref(),available_slice);
                        let year=data["date"].as_str().and_then(extract_year);
                        let year_token=year.clone().unwrap_or_else(||"无年份".into());
                        let first_author=first_author_token(&data["creators"]);
                        let clean_first_author=clean_component(&first_author);
                        let filename_author=filename_author_token(&data["creators"]);
                        let clean_filename_author=clean_component(&filename_author);
                        let clean_title=clean_component(title.trim());
                        let suggested_filename=if clean_title.is_empty(){None}else{
                            Some(truncate_filename(&format!("{year_token}-{clean_filename_author}-"),&clean_title,".md",250))
                        };
                        let bucket=if title.trim().is_empty(){None}else{Some(title_bucket(title))};
                        let mut col_paths:Vec<String>=rep["collection_ancestry"]["collections"].as_array().into_iter().flatten().filter_map(|c|{
                            if c["status"]!="traced"{return None;}
                            let segs:Vec<String>=c["ancestry"].as_array().into_iter().flatten()
                                .filter_map(|node|node["name"].as_str().map(|s|clean_component(s.trim())))
                                .filter(|s|!s.is_empty()).collect();
                            if segs.is_empty(){None}else{Some(segs.join("/"))}
                        }).collect();
                        col_paths.sort();
                        let col_rel=if let Some(first)=col_paths.first(){
                            format!("{lit_rel}/{first}")
                        }else if rep["collection_ancestry"]["status"]=="complete"&&rep["collection_ancestry"]["collections"].as_array().is_some_and(Vec::is_empty){
                            format!("{lit_rel}/未分类")
                        }else{
                            lit_rel.clone()
                        };
                        let suggested_note_relative=suggested_filename.as_ref().map(|f|format!("{col_rel}/{f}"));
                        let paired_note=|field:&str|->Option<String>{
                            if note_roots["requires_user_confirmation"]!=false{return None;}
                            let root=note_roots[field].as_str()?;
                            let suffix=col_rel.strip_prefix(&lit_rel)?;
                            Some(format!("{root}{suffix}/{}",suggested_filename.as_ref()?))
                        };
                        let suggested_asset_bucket_relative=bucket.as_ref().zip(assets_rel.as_ref()).map(|(b,root)|format!("{root}/{year_token}/{clean_first_author}/{b}"));
                        // Use the template actually selected by config_selection,
                        // not the raw profile mapping, so the skeleton and the
                        // reported selected_template always agree with the
                        // verified choice (e.g. a fallback to the unique template
                        // in the root when the mapped file is missing).
                        let effective_tpl_root=selection["template_root_canonical"].as_str()
                            .or_else(||selection["template_root"].as_str());
                        let effective_tpl_file=selection["template"]["file"].as_str();
                        let tpl_skeleton=extract_template_skeleton(effective_tpl_root,effective_tpl_file,item_type);
                        let atts:Vec<Value>=rep["attachments"].as_array().into_iter().flatten().map(|a|json!({
                            "key":a["key"],"link_mode":a["link_mode"],"declared_mime":a["declared_mime"],
                            "filename":a["raw"]["data"]["filename"],"title":a["raw"]["data"]["title"],
                            "url":a["raw"]["data"]["url"],"local":a["local"],
                        })).collect();
                        let is_pdf=|a:&Value|a["declared_mime"].as_str().is_some_and(|m|m.contains("pdf"))||a["filename"].as_str().is_some_and(|f|f.to_ascii_lowercase().ends_with(".pdf"));
                        let multiple_pdfs=atts.iter().filter(|a|is_pdf(a)).count()>1;
                        let supplementary_candidates=atts.iter().filter_map(|a| {
                            let hint=["filename","title"].into_iter().filter_map(|field|a[field].as_str()).any(|s|{
                                let s=s.to_ascii_lowercase();
                                ["supp","appendix","-si","_si","补充材料","附件"].iter().any(|hint|s.contains(*hint))
                            });
                            let video=a["declared_mime"].as_str().is_some_and(|m|m.starts_with("video/"))||a["filename"].as_str().is_some_and(|name|{
                                matches!(name.rsplit('.').next().unwrap_or_default().to_ascii_lowercase().as_str(),"mp4"|"webm"|"mov"|"m4v"|"avi"|"mkv")
                            });
                            let reason=if video{"video_attachment"}else if hint{"supplement_label"}else if multiple_pdfs&&is_pdf(a){"multiple_pdfs"}else{return None;};
                            Some(json!({"reason":reason,"attachment":a}))
                        }).collect::<Vec<_>>();
                        let has_supplement=!supplementary_candidates.is_empty();
                        let mut work_dirs=Value::Null;
                        if create_work_dirs{
                            if let Some(ref wd)=suggested_dir{
                                let wp=Path::new(wd);
                                if pipeline::ensure_outside_vault(&wp.join("probe")).is_ok(){
                                    if let Some(base) = work_root.map(Path::new) {
                                        ensure_work_outside(base, vault_root)?;
                                        fs::create_dir_all(base)?;
                                        ensure_work_outside(base, vault_root)?;
                                    }
                                    ensure_work_outside(wp, vault_root)?;
                                    fs::create_dir_all(wp)?;
                                    ensure_work_outside(wp, vault_root)?;
                                    let input=wp.join("input");
                                    let evidence=wp.join("evidence");
                                    let out_assets=wp.join("output").join("assets");
                                    let backups=wp.join("work").join("backups");
                                    for d in [&input,&evidence,&out_assets,&backups]{let _=fs::create_dir_all(d);}
                                    work_dirs=json!({
                                        "root":wd,
                                        "input":path_text(&input)?,
                                        "evidence":path_text(&evidence)?,
                                        "output_assets":path_text(&out_assets)?,
                                        "backups":path_text(&backups)?,
                                    });
                                }
                            }
                        }
                        return Ok(json!({
                            "schema_version":1,"status":loaded["status"],"onboarding_pending":loaded["onboarding_pending"],
                            "profile_path":loaded["profile_path"],"profile":profile,"validation":loaded["validation"],
                            "zotero_probe":zotero_probe,"available_templates":available_templates,"search":search_summary,
                            "asset_selection":asset_selection,"note_root_selection":note_roots,"config_selection":selection,
                            "item_inspection":{
                                "item_key":key,"itemType":item_type,"title":title,"date":data["date"],
                                "DOI":data["DOI"],"url":data["url"],"declared_language":rep["declared_language"],
                                "collection_ancestry":rep["collection_ancestry"],"arxiv_id":arxiv_id,
                                "selected_template":effective_tpl_file.map(str::to_owned),"template_skeleton":tpl_skeleton,
                                "attachments":atts,"has_supplement_attachments":has_supplement,
                                "supplementary_candidates":supplementary_candidates,
                                "local_version_consistent":rep["local_version_consistent"],"raw":rep["raw"],
                            },
                            "naming_plan":{
                                "year":year,"year_token":year_token,"author_token":clean_filename_author,"first_author":first_author,"attachment_first_author":clean_first_author,
                                "filename":suggested_filename,"title_bucket":bucket,
                                "literature_relative":lit_rel,"assets_relative":assets_rel,
                                "source_note_relative":paired_note("source_relative"),"translation_note_relative":paired_note("translation_relative"),
                                "collection_relative":col_rel,"suggested_note_relative":suggested_note_relative,
                                "suggested_asset_bucket_relative":suggested_asset_bucket_relative,
                            },
                            "suggested_item_work_dir":suggested_dir,
                            "work_dirs":work_dirs,
                            "generic_user_directory_used":false,
                        }));
                    }
                    Err(e)=>{
                        return Ok(json!({
                            "schema_version":1,"status":loaded["status"],"onboarding_pending":loaded["onboarding_pending"],
                            "profile_path":loaded["profile_path"],"profile":profile,"validation":loaded["validation"],
                            "zotero_probe":zotero_probe,"available_templates":available_templates,"search":search_summary,
                            "asset_selection":asset_selection,"note_root_selection":note_roots,"config_selection":base_selection.clone(),
                            "item_inspection_error":files::error_text(&e),
                            "generic_user_directory_used":false,
                        }));
                    }
                }
            }
        }
    }
    Ok(json!({
        "schema_version":1,"status":loaded["status"],"onboarding_pending":loaded["onboarding_pending"],
        "profile_path":loaded["profile_path"],"profile":profile,"validation":loaded["validation"],
        "zotero_probe":zotero_probe,"available_templates":available_templates,"search":search_summary,
        "asset_selection":asset_selection,"note_root_selection":note_roots,"config_selection":base_selection,
        "generic_user_directory_used":false,
    }))
}

#[cfg(test)]
mod tests{
    #[test]
    fn stage_requires_direct_run_and_tolerates_missing_preview_directory() {
        let project = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let scratch = tempfile::Builder::new().prefix(".tmp-stage-path-").tempdir_in(project).unwrap();
        let work = scratch.path().join(".z2o_work");
        let run = work.join("abc");
        let layout = run.join("evidence").join("pdf-layout").join("snapshot");
        fs::create_dir_all(&layout).unwrap();
        let nested = run.join("nested");
        fs::create_dir(&nested).unwrap();
        let staged=stage_workspace(scratch.path(), "prepare-1", Some(&run)).unwrap();
        let run=files::canonical(&run).unwrap();
        assert_eq!(crate::path(&staged["work_dir"]).unwrap(),run);
        assert_eq!(crate::path(&staged["stage_dir"]).unwrap(),run.join("work/stage-runs/prepare-1"));
        assert!(stage_workspace(scratch.path(), "abc", Some(&nested)).is_err());
        fs::write(work.join("bad"), "not a directory").unwrap();
        assert!(stage_workspace(scratch.path(), "bad", None).is_err());
        let manifest = layout.join("visual-review-regions.json");
        fs::write(&manifest, r#"{"rendered_pages":[{"path":"missing","sha256":"unused"}]}"#).unwrap();
        assert_eq!(clean_stage_pages(scratch.path(), "abc", &manifest, true).unwrap()["pages"], json!([]));
        #[cfg(unix)]
        {
            let alias = work.join("alias");
            std::os::unix::fs::symlink(&run, &alias).unwrap();
            assert!(clean_stage_pages(scratch.path(), "alias", &manifest, true).is_err());
        }
    }

    use super::*;
    #[test]
    fn rejects_mistyped_profile_fields() {
        for (path, invalid, diagnostic) in [
            ("/schema_version", json!(1.5), "schema_version"),
            ("/skill", json!(42), "skill"),
            ("/skill", Value::Null, "skill"),
            ("/paths", json!([]), "paths"),
            ("/paths/obsidian_cli", json!(" "), "paths.obsidian_cli"),
            ("/templates/article", json!([]), "templates.article"),
            ("/zotero_library/type", json!("team"), "zotero_library.type"),
            ("/zotero_library/id", json!(-1), "zotero_library.id"),
            ("/zotero_library/id", json!(1.5), "zotero_library.id"),
            ("/zotero_library/name", json!(42), "zotero_library.name"),
            ("/preferences", json!(false), "preferences"),
            (
                "/preferences/formula_table_enhancement",
                json!("unknown"),
                "preferences.formula_table_enhancement",
            ),
            (
                "/preferences/arxiv_tex_auto",
                json!("true"),
                "preferences.arxiv_tex_auto",
            ),
            ("/provenance", json!(false), "provenance"),
            ("/provenance/notes", json!({}), "provenance.notes"),
            (
                "/preferences/transparent_figure",
                json!([]),
                "preferences.transparent_figure",
            ),
            (
                "/provenance/notes",
                json!(["ok", null]),
                "provenance.notes[1]",
            ),
            (
                "/provenance/recorded_by",
                json!(false),
                "provenance.recorded_by",
            ),
            ("/updated_at", json!("yesterday"), "updated_at"),
        ] {
            let mut profile = defaults();
            profile["templates"]["article"] = Value::Null;
            profile["zotero_library"] = json!({"type":"user","id":0,"name":null});
            *profile.pointer_mut(path).unwrap() = invalid;
            assert!(validate(&profile)
                .unwrap_err()
                .to_string()
                .contains(diagnostic));
        }
        let mut profile = defaults();
        profile.as_object_mut().unwrap().remove("skill");
        profile["preferences"]
            .as_object_mut()
            .unwrap()
            .remove("transparent_figure");
        validate(&profile).unwrap();
    }

    fn root()->tempfile::TempDir{
        let d=tempfile::tempdir().unwrap();
        fs::write(d.path().join("SKILL.md"),"---\nname: literature-zotero2obsidian\nversion: v0\n---\n").unwrap();
        d
    }
    /// The isolated `~/.z2o` for a test root; passed explicitly so tests never
    /// race on the process-wide `Z2O_HOME` variable.
    fn state_of(d:&tempfile::TempDir)->PathBuf{d.path().join(STATE_DIR)}
    #[cfg(windows)]
    #[test]
    fn saved_profile_uses_public_paths() {
        let dir = tempfile::tempdir().unwrap();
        let io = files::win32_entry_path(dir.path()).unwrap();
        let mut profile = defaults();
        profile["paths"]["work_root"] = json!(io);
        let saved = save_in(profile, None, Some(dir.path())).unwrap();
        assert_eq!(
            saved["profile"]["paths"]["work_root"],
            path_text(&io).unwrap()
        );
        let bytes = fs::read_to_string(saved["profile_path"].as_str().unwrap()).unwrap();
        assert!(!bytes.contains(r"\\\\?\\"));
    }
    #[test]
    fn profile_is_user_state_atomic_and_round_trips(){
        let d=root();let skill=d.path();
        let state=d.path().join(STATE_DIR);
        let canonical_state=state.clone();
        let first=load_in(Some(skill),true,Some(d.path())).unwrap();
        assert_eq!(first["status"],"uninitialized");
        assert_eq!(first["onboarding_pending"],false);
        assert_eq!(first["profile"]["preferences"]["formula_table_enhancement"],"bundled");
        assert!(first["ocr_bundled_status"].is_object());
        assert!(first["profile_path"].as_str().unwrap().starts_with(&path_text(&canonical_state).unwrap()));
        let mut legacy=first["profile"].clone();
        legacy["paths"]["obsidian_vault_root"]=json!(path_text(&canonical_state).unwrap());
        legacy["preferences"]["formula_table_enhancement"]=json!("unasked");
        save_in(legacy,Some(skill),Some(d.path())).unwrap();
        let legacy_loaded=load_in(Some(skill),true,Some(d.path())).unwrap();
        assert_eq!(legacy_loaded["status"],"configured");
        assert_eq!(legacy_loaded["onboarding_pending"],false);
        assert_eq!(legacy_loaded["profile"]["preferences"]["formula_table_enhancement"],"unasked");
        let mut profile=first["profile"].clone();
        profile["paths"]["obsidian_vault_root"]=json!(path_text(&canonical_state).unwrap());
        profile["preferences"]["formula_table_enhancement"]=json!("native");
        let saved=save_in(profile,Some(skill),Some(d.path())).unwrap();
        assert_eq!(saved["status"],"saved");
        let again=load_in(Some(skill),true,Some(d.path())).unwrap();
        assert_eq!(again["status"],"configured");
        assert_eq!(again["onboarding_pending"],false);
        assert_eq!(again["validation"]["paths"]["obsidian_vault_root"]["status"],"ok");
        assert_eq!(again["profile"]["preferences"]["arxiv_tex_auto"],true);
    }
    #[test]
    fn patch_updates_only_given_preferences_and_rejects_bad_values(){
        let d=root();let skill=d.path();
        patch_in(json!({"preferences":{"formula_table_enhancement":"ocr"}}),Some(skill),Some(d.path())).unwrap();
        let row=load_in(Some(skill),false,Some(d.path())).unwrap();
        assert_eq!(row["profile"]["preferences"]["formula_table_enhancement"],"ocr");
        assert_eq!(row["profile"]["preferences"]["transparent_figure"],"preserve_original");
        assert!(patch_in(json!({"preferences":{"formula_table_enhancement":"always"}}),Some(skill),Some(d.path())).is_err());
    }
    #[test]
    fn missing_recorded_path_is_reported_for_targeted_refresh(){
        let d=root();let skill=d.path();
        let mut p=defaults();
        p["paths"]["literature_root"]=json!(skill.join("missing-root").to_string_lossy());
        save_in(p,Some(skill),Some(d.path())).unwrap();
        let row=load_in(Some(skill),true,Some(d.path())).unwrap();
        assert_eq!(row["status"],"stale_paths");
        assert_eq!(row["validation"]["paths"]["literature_root"]["status"],"missing");
    }
    #[cfg(windows)]
    #[test]
    fn vault_directory_identity() {
        let temp = tempfile::tempdir().unwrap();
        for (i, (a, b, same)) in [
            ("ß", "SS", false),
            ("ß", "ẞ", false),
            ("İ", "i̇", false),
            ("ä", "Ä", true),
            ("Ａ", "A", false),
            ("ж", "Ж", true),
            ("ς", "Σ", false),
        ]
        .into_iter()
        .enumerate()
        {
            let base = temp.path().join(i.to_string());
            let first = base.join(a);
            let second = base.join(b);
            fs::create_dir_all(&first).unwrap();
            fs::write(first.join("marker"), "first").unwrap();
            fs::create_dir_all(&second).unwrap();
            fs::write(second.join("marker"), "second").unwrap();
            let readback = fs::read_to_string(first.join("marker")).unwrap();
            if a != "ς" {
                assert_eq!(readback == "second", same, "{a}/{b}: {readback}");
            }
            assert_eq!(
                work_inside_vault(&second, &first),
                readback == "second",
                "{a}/{b}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn existing_vault_aliases() {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        #[link(name = "kernel32")]
        extern "system" {
            fn GetShortPathNameW(long: *const u16, short: *mut u16, size: u32) -> u32;
        }
        let temp = tempfile::tempdir().unwrap();
        let vault = temp.path().join("long vault directory name");
        let outside = temp.path().join("outside");
        fs::create_dir_all(vault.join("nested")).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(vault.join("marker"), "vault").unwrap();
        let test_alias = |alias: &Path| {
            assert_eq!(fs::read(alias.join("marker")).unwrap(), b"vault");
            assert!(work_inside_vault(&vault.join("nested"), alias));
            assert!(work_inside_vault(&alias.join("nested"), &vault));
            assert!(!work_inside_vault(&outside, alias));
            eprintln!("Verified {alias:?} marker=vault");
        };
        let wide: Vec<_> = vault.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut short = vec![0; 32768];
        let n = unsafe { GetShortPathNameW(wide.as_ptr(), short.as_mut_ptr(), short.len() as u32) };
        if n > 0 && (n as usize) < short.len() {
            let alias = PathBuf::from(std::ffi::OsString::from_wide(&short[..n as usize]));
            if alias != vault {
                test_alias(&alias);
            }
        }
        let raw = path_text(&vault).unwrap();
        if raw.as_bytes().get(1) == Some(&b':') {
            let unc = PathBuf::from(format!(r"\\localhost\{}{}{}", &raw[..1], '$', &raw[2..]));
            if unc.is_dir() {
                test_alias(&unc);
            }
        }
        if let (Some(base), Some(mapped)) = (
            std::env::var_os("Z2O_TEST_SUBST_BASE"),
            std::env::var_os("Z2O_TEST_SUBST_ROOT"),
        ) {
            test_alias(&Path::new(&mapped).join(vault.strip_prefix(base).unwrap()));
        }
    }

    #[cfg(windows)]
    #[test]
    fn vault_boundary_without_existing_directories() {
        let temp = tempfile::tempdir().unwrap();
        let vault = temp.path().join("WORKCASE");
        for name in [
            r"workcase",
            r"WorkCase\nested",
            r"workcase\.",
            r"workcase.",
            r"workcase...\nested",
            r"workcase \nested",
            r"workcase\",
        ] {
            assert!(work_inside_vault(&temp.path().join(name), &vault));
        }
        assert!(!work_inside_vault(&temp.path().join("workcase2"), &vault));
        assert!(!work_inside_vault(&temp.path().join("workcase…"), &vault));
        let home = temp.path().join("profile-home");
        for work in [r"workcase.", r"workcase...\nested", r"workcase \nested"] {
            let patch =
                json!({"paths":{"work_root":temp.path().join(work),"obsidian_vault_root":vault}});
            let error = patch_in(patch, None, Some(&home)).unwrap_err();
            assert!(error.to_string().contains("strictly outside"));
        }
        let base = files::win32_entry_path(temp.path()).unwrap();
        assert!(windows_path_within(
            &base.join(r"other\..\VÄULT\leaf"),
            &temp.path().join("väult")
        ));
    }

    #[test]
    fn cli_command_is_valid_and_item_subdir_work_root_is_rejected(){
        let d=root();let skill=d.path();
        let vault=skill.join("vault");fs::create_dir(&vault).unwrap();
        let mut p=defaults();
        p["paths"]["obsidian_vault_root"]=json!(path_text(&vault).unwrap());
        p["paths"]["obsidian_cli"]=json!("obsidian");
        let work_base=skill.join("work-root");fs::create_dir(&work_base).unwrap();
        p["paths"]["work_root"]=json!(path_text(&work_base).unwrap());
        save_in(p.clone(),Some(skill),Some(d.path())).unwrap();
        let loaded=load_in(Some(skill),true,Some(d.path())).unwrap();
        assert_eq!(loaded["status"],"configured");
        assert_eq!(loaded["validation"]["valid"],true);
        assert!(matches!(loaded["validation"]["paths"]["obsidian_cli"]["status"].as_str(),Some("ok"|"command_not_found")));

        let mut bad=p.clone();
        bad["paths"]["work_root"]=json!(path_text(&work_base.join("persistent-mayer-5U5RW3TA")).unwrap());
        assert!(save_in(bad,Some(skill),Some(d.path())).is_err());

        let mut inside=p;
        inside["paths"]["work_root"]=json!(path_text(&vault.join("work")).unwrap());
        assert!(save_in(inside,Some(skill),Some(d.path())).is_err());
    }
    #[test]
    fn sha1_bucket_locate_parent_root_and_author_year_helpers(){
        assert_eq!(sha1_hex(b"abc"),"a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(title_bucket("  Persistent Mayer path homology and Mayer path Laplacian\n"),"deebf3806b1cd4a8");
        assert_eq!(extract_year("2024-03-15"),Some("2024".into()));
        assert_eq!(first_author_token(&json!([{"creatorType":"author","firstName":"Hao","lastName":"Fan"}])),"Fan");
        assert_eq!(first_author_token(&json!([{"creatorType":"author","firstName":"三","lastName":"张"}])),"张三");
        assert_eq!(filename_author_token(&json!([])),"未知作者");
        assert_eq!(filename_author_token(&json!([{"creatorType":"author","firstName":"Hao","lastName":"Fan"}])),"Fan");
        assert_eq!(filename_author_token(&json!([
            {"creatorType":"author","firstName":"Dilan","lastName":"Karaguler"},
            {"creatorType":"author","firstName":"Guo-Wei","lastName":"Wei"}
        ])),"Karaguler and Wei");
        assert_eq!(filename_author_token(&json!([
            {"creatorType":"author","firstName":"Dilan","lastName":"Karaguler"},
            {"creatorType":"author","firstName":"Guo-Wei","lastName":"Wei"},
            {"creatorType":"author","firstName":"Jane","lastName":"Smith"}
        ])),"Karaguler et al");
        assert_eq!(filename_author_token(&json!([
            {"creatorType":"author","firstName":"三","lastName":"张"},
            {"creatorType":"author","firstName":"四","lastName":"李"}
        ])),"张三 and 李四");
        assert_eq!(filename_author_token(&json!([
            {"creatorType":"author","firstName":"三","lastName":"张"},
            {"creatorType":"author","firstName":"四","lastName":"李"},
            {"creatorType":"author","firstName":"五","lastName":"王"}
        ])),"张三 et al");
    }
    #[test]
    fn sha1_bucket_locate_parent_root_and_author_year_helpers_cont(){
        let repo=tempfile::tempdir().unwrap();
        let tpl_dir=repo.path().join("tpl");fs::create_dir(&tpl_dir).unwrap();
        fs::write(tpl_dir.join("preprint.md"),"<%*\nconst yaml=['---','类型: '+JSON.stringify(type),'年份: '+year,'关键词: '+JSON.stringify(profile.keywords||[])];if(d.itemType==='journalArticle')yaml.push('期刊名: '+JSON.stringify(d.publicationTitle||''));\n%>\n").unwrap();
        let sk_pre=extract_template_skeleton(tpl_dir.to_str(),Some("preprint.md"),"preprint");
        assert_eq!(sk_pre["template_kind"],"templater_js");
        assert_eq!(sk_pre["type_label"],"预印本");
        assert_eq!(sk_pre["frontmatter_keys"],json!(["类型","年份","关键词"]));
        let sk_journal=extract_template_skeleton(tpl_dir.to_str(),Some("preprint.md"),"journalArticle");
        assert_eq!(sk_journal["type_label"],"期刊论文");
        assert_eq!(sk_journal["frontmatter_keys"],json!(["类型","年份","关键词","期刊名"]));

        let nested_skill=repo.path().join(SKILL);
        fs::create_dir_all(&nested_skill).unwrap();
        fs::write(nested_skill.join("SKILL.md"),"---\nname: literature-zotero2obsidian\nversion: v0\n---\n").unwrap();
        let loc=locate_in(Some(repo.path()),Some(repo.path())).unwrap();
        let state=repo.path().join(STATE_DIR);
        assert_eq!(loc["state_root"],path_text(&state).unwrap());
        assert_eq!(loc["profile_path"],path_text(&state.join(RELATIVE)).unwrap());
    }
    #[test]
    fn relative_state_home_is_absolute_before_io() {
        let root = state_root_from(Some(PathBuf::from("relative-home"))).unwrap();
        assert!(root.is_absolute());
        assert_eq!(
            files::public_path(&root).as_ref(),
            std::env::current_dir()
                .unwrap()
                .join("relative-home")
                .join(STATE_DIR)
        );
    }
    #[test]
    fn legacy_skill_local_profile_migrates_into_user_state_once(){
        let d=root();let skill=d.path();
        let mut p=defaults();
        p["paths"]["literature_root"]=json!(skill.join("lit").to_string_lossy());
        let legacy=skill.join(LEGACY_RELATIVE);
        fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        let mut bytes=serde_json::to_vec_pretty(&p).unwrap();bytes.push(b'\n');
        fs::write(&legacy,&bytes).unwrap();
        let first=migrate_legacy_in(Some(skill),Some(d.path())).unwrap();
        assert_eq!(first["migrated"],true);
        assert_eq!(fs::read(state_of(&d).join(RELATIVE)).unwrap(),bytes);
        // Idempotent: a second call leaves the migrated state untouched.
        let second=migrate_legacy_in(Some(skill),Some(d.path())).unwrap();
        assert_eq!(second["migrated"],false);
        assert_eq!(second["reason"],"state_present");
        // The skill tree is never written: the legacy file is only read.
        assert_eq!(fs::read(&legacy).unwrap(),bytes);
    }
    #[test]
    fn profile_directory_is_reported_as_unusable_not_uninitialized(){
        let d=root();let skill=d.path();
        let state=d.path().join(STATE_DIR);fs::create_dir_all(state.join(RELATIVE)).unwrap();
        let loc=locate_in(Some(skill),Some(d.path())).unwrap();
        assert_eq!(loc["status"],"unusable");
        assert_eq!(loc["exists"],true);
        assert_eq!(loc["writable"],true);
        assert!(load_in(Some(skill),false,Some(d.path())).is_err(),"a directory at profile.json must not be treated as first run");
        assert!(state.join(RELATIVE).is_dir());
    }
    #[test]
    fn load_does_not_migrate_legacy_profile_as_a_read_side_effect(){
        let d=root();let skill=d.path();
        let mut p=defaults();
        p["paths"]["literature_root"]=json!(skill.join("lit").to_string_lossy());
        let legacy=skill.join(LEGACY_RELATIVE);
        fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        let mut bytes=serde_json::to_vec_pretty(&p).unwrap();bytes.push(b'\n');
        fs::write(&legacy,&bytes).unwrap();
        let loaded=load_in(Some(skill),false,Some(d.path())).unwrap();
        assert_eq!(loaded["status"],"uninitialized");
        assert_eq!(loaded["legacy_profile_present"],true);
        assert!(!state_of(&d).join(RELATIVE).exists());
        assert!(!state_of(&d).exists());
        let loc=locate_in(Some(skill),Some(d.path())).unwrap();
        assert_eq!(loc["legacy_profile_present"],true);
        assert!(!loc["exists"].as_bool().unwrap());
        assert!(!state_of(&d).exists());
        assert_eq!(fs::read(&legacy).unwrap(),bytes);
    }
    #[test]
    fn concurrent_profile_patches_all_survive(){
        let d=root();let skill=d.path();
        let home=d.path().to_owned();
        let handles:Vec<_>=(0..4).map(|i|{
            let root=skill.to_owned();
            let home=home.clone();
            std::thread::spawn(move||(i,patch_in(json!({"note":{format!("writer_{i}"):i}}),Some(&root),Some(&home))))
        }).collect();
        let mut done=Vec::new();
        for h in handles{if let Ok(pair)=h.join(){done.push(pair);}}
        // The target lock is non-blocking, so a writer may legitimately lose the
        // race. Every writer that reported success must still be present; a writer
        // that reported failure must not have silently dropped its key.
        let row=load_in(Some(skill),false,Some(d.path())).unwrap();
        assert_eq!(row["status"],"configured");
        let notes=row["profile"]["note"].as_object().expect("notes object");
        for (i,r) in done{
            let key=format!("writer_{i}");
            let present=notes.get(&key).and_then(Value::as_u64);
            match r{
                Ok(_)=>assert_eq!(present,Some(i as u64),"lost successful patch {key}"),
                Err(_)=>assert_eq!(present,None,"failed patch {key} must not appear"),
            }
        }
    }
    fn selection_profile(vault:&Path,lit:&Path,tpl:Option<&Path>,glossary:Option<&Path>)->Value{
        json!({"paths":{
            "obsidian_vault_root":path_text(vault).unwrap(),
            "literature_root":path_text(lit).unwrap(),
            "template_root":tpl.map(|p|path_text(p).unwrap()),
            "glossary_path":glossary.map(|p|path_text(p).unwrap()),
        }})
    }
    #[test]
    fn config_selection_skips_confirmation_for_a_unique_verified_combo(){
        let d=tempfile::tempdir().unwrap();
        let vault=d.path().join("Vault");
        let lit=vault.join("文献");
        let tpl=lit.join("template");
        fs::create_dir_all(&tpl).unwrap();
        fs::write(tpl.join("preprint.md"),"# preprint\n").unwrap();
        fs::write(tpl.join("journal-article.md"),"# journal\n").unwrap();
        fs::write(tpl.join("glossary.md"),"# glossary\n").unwrap();
        let profile=selection_profile(&vault,&lit,Some(&tpl),Some(&tpl.join("glossary.md")));
        let sel=config_selection(&profile,Some("preprint"),Some("preprint.md"),None);
        assert_eq!(sel["status"],"selected");
        assert_eq!(sel["requires_user_confirmation"],false);
        assert_eq!(sel["template"]["file"],"preprint.md");
        assert_eq!(sel["glossary"]["source"],"explicit_glossary_path");
        // When literature_root and obsidian_vault_root resolve to the same
        // directory, both discovery paths point at the same `template` dir and
        // must dedupe to a single candidate (otherwise it would look ambiguous).
        let same_tpl=vault.join("template");
        fs::create_dir_all(&same_tpl).unwrap();
        fs::write(same_tpl.join("preprint.md"),"# preprint\n").unwrap();
        fs::write(same_tpl.join("glossary.md"),"# glossary\n").unwrap();
        let same=selection_profile(&vault,&vault,None,None);
        let sel=config_selection(&same,Some("preprint"),Some("preprint.md"),None);
        assert_eq!(sel["status"],"selected");
        assert_eq!(sel["candidates"].as_array().unwrap().len(),1);
        assert_eq!(sel["template"]["source"],"type_mapping");
    }
    #[test]
    fn config_selection_accepts_a_configured_library_without_an_item_type(){
        let d=tempfile::tempdir().unwrap();
        let vault=d.path().join("Vault");
        let lit=vault.join("文献");
        let tpl=lit.join("template");
        fs::create_dir_all(&tpl).unwrap();
        for name in ["preprint.md","journal-article.md","conference-paper.md"]{
            fs::write(tpl.join(name),"# template\n").unwrap();
        }
        fs::write(tpl.join("glossary.md"),"# glossary\n").unwrap();
        let mut profile=selection_profile(&vault,&lit,Some(&tpl),Some(&tpl.join("glossary.md")));
        profile["templates"]=json!({"preprint":"preprint.md","journalArticle":"journal-article.md","conferencePaper":"missing.md"});
        let sel=config_selection(&profile,None,None,None);
        assert_eq!(sel["status"],"selected");
        assert_eq!(sel["requires_user_confirmation"],false);
        assert_eq!(sel["template"]["source"],"profile_type_mapping");
        assert_eq!(sel["templates"].as_array().unwrap().len(),3);
        // Without a type mapping and without any usable template, a general
        // preflight still reports the missing template set.
        let mut bare=selection_profile(&vault,&lit,Some(&tpl),Some(&tpl.join("glossary.md")));
        bare["templates"]=json!({"preprint":"missing.md"});
        fs::remove_file(tpl.join("preprint.md")).unwrap();
        fs::remove_file(tpl.join("journal-article.md")).unwrap();
        fs::remove_file(tpl.join("conference-paper.md")).unwrap();
        let sel=config_selection(&bare,None,None,None);
        assert_eq!(sel["status"],"template_missing");
        assert_eq!(sel["requires_user_confirmation"],true);
    }
    #[test]
    fn config_selection_reports_ambiguity_missing_glossary_and_broken_explicit_path(){
        let d=tempfile::tempdir().unwrap();
        let vault=d.path().join("Vault");
        let lit=vault.join("文献");
        let tpl=lit.join("template");
        let vault_tpl=vault.join("template");
        fs::create_dir_all(&tpl).unwrap();
        fs::create_dir_all(&vault_tpl).unwrap();
        fs::write(tpl.join("preprint.md"),"# preprint\n").unwrap();
        fs::write(vault_tpl.join("preprint.md"),"# preprint\n").unwrap();
        fs::write(vault_tpl.join("glossary.md"),"# glossary\n").unwrap();
        // Two distinct candidate roots.
        let ambiguous=selection_profile(&vault,&lit,None,None);
        let sel=config_selection(&ambiguous,Some("preprint"),None,None);
        assert_eq!(sel["status"],"ambiguous");
        assert_eq!(sel["requires_user_confirmation"],true);
        assert_eq!(sel["candidates"].as_array().unwrap().len(),2);
        // The configured root is stale even though a discoverable candidate exists.
        let broken=selection_profile(&vault,&lit,Some(&d.path().join("gone")),None);
        let sel=config_selection(&broken,Some("preprint"),None,None);
        assert_eq!(sel["status"],"invalid_configuration");
        assert_eq!(sel["requires_user_confirmation"],true);
        assert!(sel["checked"].as_array().unwrap().iter().any(|r|r["invalid"].is_object()));
        // Resolved root without a glossary.
        let no_glossary=selection_profile(&vault,&lit,Some(&tpl),None);
        let sel=config_selection(&no_glossary,Some("preprint"),None,None);
        assert_eq!(sel["status"],"glossary_missing");
        assert_eq!(sel["requires_user_confirmation"],true);
    }
    #[test]
    fn config_selection_does_not_silently_replace_an_invalid_glossary_path(){
        let d=tempfile::tempdir().unwrap();
        let vault=d.path().join("Vault");
        let lit=vault.join("文献");
        let tpl=lit.join("template");
        fs::create_dir_all(&tpl).unwrap();
        fs::write(tpl.join("preprint.md"),"# preprint\n").unwrap();
        fs::write(tpl.join("glossary.md"),"# glossary\n").unwrap();
        let profile=selection_profile(&vault,&lit,Some(&tpl),Some(&d.path().join("gone-glossary.md")));
        let sel=config_selection(&profile,None,None,None);
        assert_eq!(sel["status"],"invalid_configuration");
        assert_eq!(sel["requires_user_confirmation"],true);
        assert_eq!(sel["glossary"],Value::Null);
        assert!(sel["glossary_invalid"].is_object());
    }
    #[cfg(windows)]
    #[test]
    fn config_selection_requires_a_readable_glossary_file(){
        use std::os::windows::fs::OpenOptionsExt;
        let d=tempfile::tempdir().unwrap();
        let vault=d.path().join("Vault");
        let lit=vault.join("文献");
        let tpl=lit.join("template");
        fs::create_dir_all(&tpl).unwrap();
        fs::write(tpl.join("preprint.md"),"# preprint\n").unwrap();
        let glossary=tpl.join("glossary.md");
        fs::write(&glossary,"# glossary\n").unwrap();
        let locked=fs::OpenOptions::new().read(true).share_mode(0).open(&glossary).unwrap();
        let profile=selection_profile(&vault,&lit,Some(&tpl),Some(&glossary));
        let sel=config_selection(&profile,None,None,None);
        assert_eq!(sel["status"],"invalid_configuration");
        assert_eq!(sel["requires_user_confirmation"],true);
        assert_eq!(sel["glossary"],Value::Null);
        assert_eq!(sel["glossary_invalid"]["path"],path_text(&glossary).unwrap());
        drop(locked);
    }
    #[test]
    fn config_selection_is_empty_when_nothing_is_configured(){
        let d=tempfile::tempdir().unwrap();
        let vault=d.path().join("Vault");
        let lit=vault.join("文献");
        fs::create_dir_all(&lit).unwrap();
        let profile=selection_profile(&vault,&lit,None,None);
        let sel=config_selection(&profile,None,None,None);
        assert_eq!(sel["status"],"not_configured");
        assert_eq!(sel["requires_user_confirmation"],true);
        assert_eq!(sel["template_root"],Value::Null);
    }
    #[test]
    fn config_selection_does_not_treat_the_explicit_glossary_file_as_a_template(){
        // The only Markdown file in the root is also the explicit glossary
        // (terms.md). It must not be counted as a usable template, so the
        // selection must not silently become `selected`.
        let d=tempfile::tempdir().unwrap();
        let vault=d.path().join("Vault");
        let lit=vault.join("文献");
        let tpl=lit.join("template");
        fs::create_dir_all(&tpl).unwrap();
        fs::write(tpl.join("terms.md"),"# terms\n").unwrap();
        let profile=selection_profile(&vault,&lit,Some(&tpl),Some(&tpl.join("terms.md")));
        // No type mapping: the sole md file is the glossary, so no template.
        let sel=config_selection(&profile,None,None,None);
        assert_eq!(sel["status"],"template_missing");
        assert_eq!(sel["requires_user_confirmation"],true);
        // With an item type and a mapping to the same file, it must also be
        // rejected as a template.
        let mut mapped=profile.clone();
        mapped["templates"]=json!({"preprint":"terms.md"});
        let sel=config_selection(&mapped,Some("preprint"),Some("terms.md"),None);
        assert_ne!(sel["status"],"selected");
        assert_eq!(sel["requires_user_confirmation"],true);
    }
    #[test]
    fn config_selection_rejects_non_markdown_and_traversal_template_mappings(){
        let d=tempfile::tempdir().unwrap();
        let vault=d.path().join("Vault");
        let lit=vault.join("文献");
        let tpl=lit.join("template");
        fs::create_dir_all(&tpl).unwrap();
        fs::write(tpl.join("glossary.md"),"# glossary\n").unwrap();
        // A non-markdown file and a file outside the root via `..`.
        fs::write(tpl.join("notes.txt"),"# not a template\n").unwrap();
        // Place the traversal target next to the template root so that
        // `../outside.md` resolves to an existing, readable file. This ensures
        // the rejection is due to the traversal check, not a missing file.
        let outside=tpl.parent().unwrap().join("outside.md");
        fs::write(&outside,"# outside\n").unwrap();
        // Read the file back through the exact mapping path the selector will
        // join (`tpl/../outside.md`) so the rejection is proven to be about the
        // traversal rule, not a missing/unreadable file.
        let via_mapping=tpl.join("../outside.md");
        assert_eq!(fs::read_to_string(&via_mapping).unwrap(),"# outside\n");
        let profile=selection_profile(&vault,&lit,Some(&tpl),Some(&tpl.join("glossary.md")));
        // Mapping to notes.txt must not be accepted as a template.
        let mut p1=profile.clone();
        p1["templates"]=json!({"preprint":"notes.txt"});
        let sel=config_selection(&p1,Some("preprint"),Some("notes.txt"),None);
        assert_ne!(sel["status"],"selected");
        assert_eq!(sel["requires_user_confirmation"],true);
        // Mapping to ../outside.md (escapes the root) must not be accepted, even
        // though the target file exists and is readable.
        let mut p2=profile.clone();
        p2["templates"]=json!({"preprint":"../outside.md"});
        let sel=config_selection(&p2,Some("preprint"),Some("../outside.md"),None);
        assert_ne!(sel["status"],"selected");
        assert_eq!(sel["requires_user_confirmation"],true);
        // Mapping directly to glossary.md must not be accepted either.
        let mut p3=profile.clone();
        p3["templates"]=json!({"preprint":"glossary.md"});
        let sel=config_selection(&p3,Some("preprint"),Some("glossary.md"),None);
        assert_ne!(sel["status"],"selected");
        assert_eq!(sel["requires_user_confirmation"],true);
        // Mapping to an absolute path (even one that exists and is readable)
        // must be rejected: a mapping value must be a single plain file name.
        let abs=outside.to_str().unwrap();
        let mut p4=profile.clone();
        p4["templates"]=json!({"preprint":abs});
        let sel=config_selection(&p4,Some("preprint"),Some(abs),None);
        assert_ne!(sel["status"],"selected");
        assert_eq!(sel["requires_user_confirmation"],true);
        // Mapping to a subdirectory path (sub/paper.md) must be rejected too,
        // even though the target file exists and is readable.
        let sub=tpl.join("sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("paper.md"),"# paper\n").unwrap();
        assert_eq!(fs::read_to_string(tpl.join("sub/paper.md")).unwrap(),"# paper\n");
        let mut p5=profile.clone();
        p5["templates"]=json!({"preprint":"sub/paper.md"});
        let sel=config_selection(&p5,Some("preprint"),Some("sub/paper.md"),None);
        assert_ne!(sel["status"],"selected");
        assert_eq!(sel["requires_user_confirmation"],true);
    }
    #[test]
    fn config_selection_reports_the_actual_available_templates_from_the_chosen_root(){
        // Two readable templates in the auto-discovered root, no type mapping:
        // the unresolved response must list the templates actually found in
        // that root, not an empty list derived from an absent explicit root.
        let d=tempfile::tempdir().unwrap();
        let vault=d.path().join("Vault");
        let lit=vault.join("文献");
        let tpl=lit.join("template");
        fs::create_dir_all(&tpl).unwrap();
        fs::write(tpl.join("a.md"),"# a\n").unwrap();
        fs::write(tpl.join("b.md"),"# b\n").unwrap();
        fs::write(tpl.join("glossary.md"),"# glossary\n").unwrap();
        let profile=selection_profile(&vault,&lit,None,None);
        let sel=config_selection(&profile,Some("preprint"),None,None);
        assert_ne!(sel["status"],"selected");
        let avail=sel["template"]["available_templates"].as_array().unwrap();
        assert_eq!(avail.len(),2);
        let names:Vec<&str>=avail.iter().filter_map(Value::as_str).collect();
        assert!(names.contains(&"a.md"));
        assert!(names.contains(&"b.md"));
    }
}
