//! Build and install a hash-bound offline Rust skill bundle.
//! No Git, compiler, subprocess or network fetch during installation.
use anyhow::{anyhow,bail,ensure,Context,Result};
use serde_json::{json,Value};
use std::{collections::{BTreeMap,BTreeSet},fs,io::{self,Write},path::{Path,PathBuf}};
use crate::{check_ledger,check_write,files,path,path_text,ENGINE_VERSION};

pub const SKILLS:&[&str]=&[
    "literature-zotero2obsidian","literature-inspect-zotero","literature-fulltext-extract",
    "literature-translate-zh","literature-write2obsidian","literature-filename",
    "literature-note-properties","literature-header-format","literature-body-format",
    "literature-internal-links","literature-library-links","literature-supplement-materials",
];
const MAX_FILES:usize=50_000;
const MAX_TOTAL:u64=2*1024*1024*1024;
const BOUNDARY:&str="All-in-one offline Rust skill bundle. The twelve local skills, Rust executable, and bundled PP-OCRv6 OCR runtime (when packaged) are hash-verified and ready out of the box. External integrations remain separate.";
type FileMap=BTreeMap<String,Value>;
/// A Rust package/bundle target name, matching the bootstrap scripts exactly:
/// the full triple (e.g. `x86_64-pc-windows-msvc`) rather than `ARCH-OS`.
fn bundle_target()->String{crate::build_target().to_owned()}
#[cfg(windows)]
const EXE_NAME:&str="z2o.exe";
#[cfg(not(windows))]
const EXE_NAME:&str="z2o";
/// The bundled assets are staged under `staged/` inside the skill payload at
/// package time; they are published into `~/.z2o` by the installer.
const STAGED:&str="staged";
const RECEIPT:&str="runtime.json";
const OCR_PACKAGE:&str="ocr";
fn exe_name()->&'static str{EXE_NAME}
// Package-relative location of the packaged executable. It never lands in a
// skill tree; `install`/`verify_install` publish it into ~/.z2o.
fn exe_relative()->String{format!("{}/{STAGED}/{}",SKILLS[0],exe_name())}
fn ocr_relative()->String{format!("{}/{STAGED}/{OCR_PACKAGE}",SKILLS[0])}
fn pdf_relative() -> String { format!("{}/{STAGED}/pdf-native", SKILLS[0]) }

pub(crate) fn pdf_runtime_binding(directory: &Path) -> Result<Value> {
    Ok(serde_json::to_value(scan(directory, false)?)?)
}

fn pdf_files(files: &FileMap) -> FileMap {
    let prefix = format!("{}/", pdf_relative());
    files.iter().filter_map(|(path, record)| {
        path.strip_prefix(&prefix).map(|name| (name.to_owned(), record.clone()))
    }).collect()
}

fn publish_pdf_native(bundle: &Bundle, runtime: &Path) -> Result<()> {
    let expected = pdf_files(&bundle.files);
    if expected.is_empty() {
        return Ok(());
    }
    let destination = runtime.join("pdf-native");
    if destination.try_exists()? {
        ensure!(scan(&destination, false)? == expected, "Existing native PDF runtime differs from package");
        return Ok(());
    }
    let candidate = tempfile::Builder::new().prefix(".pdf-native-").tempdir_in(runtime)?;
    copy_map(&bundle.payload.join(pdf_relative()), candidate.path(), &expected)?;
    ensure!(scan(candidate.path(), false)? == expected, "Staged native PDF runtime differs from package");
    fs::rename(candidate.path(), destination)?;
    Ok(())
}
/// Directory that holds all skills (`<skills_root>/literature-...`).
fn skills_base(skills_root:&Path)->Result<PathBuf>{
    if skills_root.file_name().is_some_and(|n|SKILLS.iter().any(|s|n==*s)){
        return Ok(parent_dir(skills_root)?);
    }
    Ok(skills_root.to_owned())
}
fn parent_dir(p:&Path)->Result<PathBuf>{
    files::canonical(p.parent().context("Missing parent directory")?)
}
/// Publish the packaged executable and bundled OCR into
/// `~/.z2o/runtime/<version>/<target>/` with a `runtime.json` receipt, using the
/// same layout and completion condition as the bootstrap scripts.
fn publish_runtime(bundle:&Bundle)->Result<(PathBuf,Value)>{
    let installed=&bundle.files;
    let expected=installed.get(&exe_relative()).and_then(|r|r["sha256"].as_str()).context("Bundled runtime hash")?.to_owned();
    let exe=files::canonical(&std::env::current_exe()?)?;
    ensure!(files::snapshot(&exe)?["sha256"]==expected,"Run the exact executable bound by this package");
    let dir=files::canonical(&runtime_parent(true)?)?;
    let dest=dir.join(exe_name());
    let receipt_path=dir.join(RECEIPT);
    let target=bundle_target();
    if let Ok(verified)=runtime_receipt_for(installed){return Ok(verified);}
    let _lock=check_write::lock_target(&dir.join(RECEIPT))?;
    if let Ok(verified)=runtime_receipt_for(installed){return Ok(verified);}
    let current=installed_runtime_matches(&dest,&installed[&exe_relative()]);
    if !current{
        let mut input=fs::File::open(&exe)?;
        let mut part=tempfile::NamedTempFile::new_in(&dir)?;
        io::copy(&mut input,part.as_file_mut())?;part.as_file().sync_all()?;
        fs::set_permissions(part.path(),fs::metadata(&exe)?.permissions())?;
        ensure!(record(part.path())?["sha256"]==expected,"Published runtime hash differs");
        publish_replace(&dest,part)?;
    }
    publish_pdf_native(bundle, &dir)?;
    let ocr=published_ocr(bundle)?;
    // A receipt is only written after the executable and every OCR asset it
    // names are actually present with the bound hashes, so a later
    // `verify-install` can trust it as evidence rather than a claim.
    ensure!(installed_runtime_matches(&dest,&installed[&exe_relative()]),"Published runtime changed or cannot execute before the receipt");
    if let Some((p,s))=&ocr{
        ensure!(crate::ocr_backend::verify_package_directory(p).is_ok_and(|(_,v,_,_)|v==*s),
            "Published OCR package changed before the receipt");
    }
    let receipt=json!({"schema_version":1,"layout":2,"version":format!("v{ENGINE_VERSION}"),
        "target":target,"asset":format!("z2o-{target}{}",std::env::consts::EXE_SUFFIX),"ocr":ocr.is_some(),
        "sha256":expected,"ocr_path":ocr.as_ref().map_or(Value::Null,|(p,_)|json!(path_text(p).unwrap_or_default())),
        "ocr_sha256":ocr.as_ref().map_or(Value::Null,|(_,s)|json!(s))});
    let raw_bytes={let mut b=serde_json::to_vec_pretty(&receipt)?;b.push(b'\n');b};
    crate::pipeline::publish_replace(&receipt_path,&raw_bytes)?;
    Ok((dest,receipt))
}
/// Read a bootstrap-style completion receipt and require it to describe this
/// exact version, target and executable hash.
fn runtime_receipt(path:&Path,sha:&str,target:&str)->Option<Value>{
    let raw=read_small(path,64*1024).ok()?;
    let v=crate::parse_json(std::str::from_utf8(&raw).ok()?).ok()?;
    (v["schema_version"].as_u64()==Some(1)&&v["layout"].as_u64()==Some(2)
        &&v["version"]==json!(format!("v{ENGINE_VERSION}"))&&v["target"]==json!(target)
        &&v["sha256"]==json!(sha)).then_some(v)
}
/// Read-only: report the current runtime receipt and prove the executable and
/// OCR assets it names still exist with the bound hashes. Never publishes.
fn runtime_receipt_for(installed:&FileMap)->Result<(PathBuf,Value)>{
    let expected=installed.get(&exe_relative()).and_then(|r|r["sha256"].as_str()).context("Bundled runtime hash")?;
    let target=bundle_target();
    let dir=files::canonical(&runtime_parent(false)?)?;
    let exe=dir.join(exe_name());
    let receipt_path=dir.join(RECEIPT);
    let receipt=runtime_receipt(&receipt_path,expected,&target)
        .context("NATIVE_RUNTIME_RECEIPT_MISSING: run install to publish the runtime")?;
    let actual=installed_runtime_matches(&exe,&installed[&exe_relative()]);
    ensure!(actual,"NATIVE_RUNTIME_EXE_MISMATCH: published executable is missing or changed");
    let pdf = pdf_files(installed);
    if !pdf.is_empty() {
        ensure!(scan(&dir.join("pdf-native"), false)? == pdf, "Installed native PDF runtime differs from package");
    }
    let manifest_key=format!("{}/package.json",ocr_relative());
    if let Some(bound)=installed.get(&manifest_key){
        let store=dir.join(OCR_PACKAGE);
        let digest=crate::ocr_backend::verify_installed_package(&store).context("NATIVE_RUNTIME_OCR_MISMATCH")?;
        ensure!(bound["sha256"]==digest && store.join("package.sha256").is_file(),
            "NATIVE_RUNTIME_OCR_MISMATCH: published OCR differs from the bundle");
        let mut receipt=receipt;
        receipt["ocr_path"]=json!(path_text(&store)?);
        receipt["ocr_sha256"]=json!(digest);
        return Ok((exe,receipt));
    }
    let mut receipt=receipt;
    receipt["ocr_path"]=Value::Null;
    Ok((exe,receipt))
}
fn publish_replace(dest:&Path,part:tempfile::NamedTempFile)->Result<()>{
    part.persist(dest).map_err(|e|anyhow!("Cannot publish runtime: {}",e.error))?;Ok(())
}
/// Publish the packaged OCR package (if the bundle includes one) into
/// `runtime/<version>/<target>/ocr/` and verify every published asset. The
/// bundle root is the verified skill payload; the OCR manifest and seal are
/// read from it, never from a path recorded inside the manifest itself.
fn published_ocr(bundle: &Bundle) -> Result<Option<(PathBuf, String)>> {
    let key = format!("{}/package.json", ocr_relative());
    let Some(row) = bundle.files.get(&key) else {
        return Ok(None);
    };
    let digest = row["sha256"]
        .as_str()
        .context("Bundled OCR manifest digest")?;
    let manifest = child(&bundle.payload, &key)?;
    let result =
        crate::ocr_backend::install_package_in(&manifest, digest, None, &mut |_, _, _| {})?;
    let store = path(&result["package_root"])?;
    #[cfg(windows)]
    let store = files::win32_entry_path(&store)?;
    Ok(Some((store, digest.to_owned())))
}
/// Parent directory of the executable in `~/.z2o/runtime/<version>/<target>/`.
fn runtime_parent(create: bool) -> Result<PathBuf> {
    let p = crate::user_profile::state_root()?
        .join("runtime")
        .join(format!("v{ENGINE_VERSION}"))
        .join(bundle_target());
    if create {
        Ok(check_write::ensure_state_path(&p)?)
    } else {
        Ok(p)
    }
}
fn dir(p: &Path, create: bool) -> Result<PathBuf> {
    match fs::symlink_metadata(p) {
        Ok(m) => ensure!(
            m.is_dir() && !files::is_linked(p, &m),
            "Refusing linked/non-directory path: {}",
            files::public_path(p).display()
        ),
        Err(e) if e.kind() == io::ErrorKind::NotFound && create => fs::create_dir_all(p)?,
        Err(e) => return Err(e.into()),
    }
    let m = fs::symlink_metadata(p)?;
    ensure!(
        m.is_dir() && !files::is_linked(p, &m),
        "Refusing unsafe directory: {}",
        files::public_path(p).display()
    );
    files::canonical(p)
}
fn segment(s:&str)->Result<()>{
    ensure!(!s.is_empty()&&!matches!(s,"."|"..")&&!s.ends_with(['.',' '])&&
        !s.chars().any(|c|c.is_control()||"\\/:<>\"|?*".contains(c)),"Unsafe portable package path: {s}");
    let stem=s.split('.').next().unwrap_or("").trim_end_matches(' ').to_ascii_uppercase();
    ensure!(!["CON","PRN","AUX","NUL","CONIN$","CONOUT$"].contains(&stem.as_str())&&
        !stem.strip_prefix("COM").or_else(||stem.strip_prefix("LPT")).is_some_and(|n|n.chars().count()==1&&"123456789¹²³".contains(n)),
        "Reserved Windows package filename");
    Ok(())
}
fn relative(raw:&str)->Result<PathBuf>{
    let mut p=PathBuf::new();for s in raw.split('/'){segment(s)?;p.push(s);}Ok(p)
}
fn posix(p:&Path)->Result<String>{
    let mut parts=vec![];
    for c in p.components(){
        let std::path::Component::Normal(s)=c else{bail!("Nonportable package path");};
        let s=s.to_str().context("Non-Unicode package path")?;segment(s)?;parts.push(s);
    }
    ensure!(!parts.is_empty(),"Empty relative path");Ok(parts.join("/"))
}
// User state now lives under ~/.z2o, but a legacy skill-local `user/` subtree
// is still excluded from the payload so stale state never enters a bundle.
fn user_state(raw:&str)->bool{raw=="user"||raw.starts_with("user/")}
fn portable_key(s:&str)->String{
    use unicode_casefold::UnicodeCaseFold;
    use unicode_normalization::UnicodeNormalization;
    s.nfc()
        .collect::<String>()
        .case_fold()
        .collect::<String>()
        .nfc()
        .collect()
}
fn child(root: &Path, raw: &str) -> Result<PathBuf> {
    let rel = relative(raw)?;
    let mut p = root.to_owned();
    let count = rel.components().count();
    for (i, s) in rel.components().enumerate() {
        p.push(s);
        let m = fs::symlink_metadata(&p)?;
        ensure!(
            !files::is_linked(&p, &m)
                && (if i + 1 == count {
                    m.is_file()
                } else {
                    m.is_dir()
                }),
            "Unsafe package resource: {}",
            files::public_path(&p).display()
        );
    }
    let p=files::canonical(&p)?;ensure!(p.starts_with(root),"Package resource escaped root");Ok(p)
}
fn installed_runtime_matches(path:&Path,expected:&Value)->bool{
    if record(path).ok().as_ref()!=Some(expected){return false;}
    #[cfg(unix)]
    {
        use std::{ffi::CString,os::unix::ffi::OsStrExt};
        let Ok(name)=CString::new(path.as_os_str().as_bytes()) else{return false};
        // Ask the kernel using effective credentials, including file ACLs.
        // SAFETY: name is a live NUL-terminated path for the duration of the call.
        return unsafe {libc::faccessat(libc::AT_FDCWD,name.as_ptr(),libc::X_OK,libc::AT_EACCESS)}==0;
    }
    #[cfg(not(unix))]
    true
}
fn exec_bit(m:&fs::Metadata)->bool{
    #[cfg(unix)]{use std::os::unix::fs::PermissionsExt;return m.permissions().mode()&0o111!=0;}
    #[cfg(not(unix))]{let _=m;false}
}
fn record(p:&Path)->Result<Value>{
    check_write::no_link(p)?;let v=files::snapshot(p)?;
    Ok(json!({"sha256":v["sha256"],"size":v["size"],"executable":exec_bit(&fs::metadata(p)?)}))
}
// Exclude legacy Python implementations and their bytecode from the payload.
// Match portable paths case-insensitively.
fn disallowed_script_path(raw:&str)->bool{
    raw.split('/').any(|part|{
        let part=part.to_ascii_lowercase();
        part=="__pycache__" || part.rsplit_once('.').is_some_and(|(_,ext)|
            matches!(ext,"py"|"pyw"|"pyc"|"pyo"|"pyz"|"pyd"|"pyi"))
    })
}
fn scan(root: &Path, skip_cache: bool) -> Result<FileMap> {
    let root = dir(root, false)?;
    let mut result = BTreeMap::new();
    let mut aliases = BTreeSet::new();
    let mut stack = vec![root.clone()];
    let mut total = 0u64;
    while let Some(p) = stack.pop() {
        for e in fs::read_dir(&p)? {
            let e = e?;
            let p = e.path();
            if skip_cache && p == root.join("runtime") {
                continue;
            }
            let m = fs::symlink_metadata(&p)?;
            ensure!(
                !files::is_linked(&p, &m) && (m.is_file() || m.is_dir()),
                "Refusing linked or special file: {}",
                files::public_path(&p).display()
            );
            if skip_cache
                && (e.file_name() == "__pycache__"
                    || m.is_file()
                        && p.extension()
                            .and_then(|s| s.to_str())
                            .is_some_and(|s| matches!(s, "pyc" | "pyo")))
            {
                continue;
            }
            let name = posix(p.strip_prefix(&root)?)?;
            if user_state(&name) {
                continue;
            }
            ensure!(
                aliases.insert(portable_key(&name)),
                "Ambiguous portable path: {name}"
            );
            ensure!(
                aliases.len() <= MAX_FILES,
                "Package path count exceeds budget"
            );
            if m.is_dir() {
                stack.push(p);
                continue;
            }
            total = total
                .checked_add(m.len())
                .context("Package size overflow")?;
            ensure!(total <= MAX_TOTAL, "Package exceeds byte budget");
            result.insert(name, record(&p)?);
        }
    }
    Ok(result)
}
fn read_small(p: &Path, limit: u64) -> Result<Vec<u8>> {
    check_write::no_link(p)?;
    ensure!(fs::metadata(p)?.len() <= limit, "Input exceeds size budget");
    let raw = fs::read(p)?;
    ensure!(raw.len() as u64 <= limit, "Input exceeds size budget");
    Ok(raw)
}
fn skill_header(root: &Path, name: &str, require_current: bool) -> Result<()> {
    let p = root.join("SKILL.md");
    let text = String::from_utf8(read_small(&p, 4 * 1024 * 1024)?)?;
    let first = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut lines = first.split_inclusive('\n');
    let head = lines.next().context("Skill frontmatter required")?;
    ensure!(head.trim() == "---", "Skill frontmatter required");
    let mut header = String::new();
    let mut closed = false;
    for line in lines {
        if line.trim() == "---" {
            closed = true;
            break;
        }
        header.push_str(line);
    }
    ensure!(closed, "Unclosed skill frontmatter");
    let meta = crate::yaml_nodes::load(&header)
        .map_err(|e| anyhow!("Invalid skill frontmatter: {}", e.message))?
        .value;
    ensure!(
        meta["name"] == name,
        "Unexpected skill name in {}",
        files::public_path(&p).display()
    );
    ensure!(
        !require_current || meta["version"] == format!("v{ENGINE_VERSION}"),
        "Skill version differs from packaged runner in {}",
        files::public_path(&p).display()
    );
    Ok(())
}
fn copy_file(source: &Path, dest: &Path, expected: &Value) -> Result<()> {
    check_write::no_link(source)?;
    fs::create_dir_all(dest.parent().context("Destination parent")?)?;
    let mut input = fs::File::open(source)?;
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)?;
    let n = io::copy(&mut input, &mut output)?;
    output.sync_all()?;
    drop(output);
    fs::set_permissions(dest, fs::metadata(source)?.permissions())?;
    ensure!(
        expected["size"].as_u64() == Some(n)
            && record(dest)? == *expected
            && record(source)? == *expected,
        "Package file changed during copy"
    );
    Ok(())
}
fn copy_map(src: &Path, dst: &Path, map: &FileMap) -> Result<()> {
    for (name, r) in map {
        let p = child(src, name)?;
        copy_file(&p, &dst.join(relative(name)?), r)?;
    }
    Ok(())
}
fn json_new(p: &Path, v: &Value) -> Result<Value> {
    ensure!(
        !p.exists() && !p.is_symlink(),
        "Keep prior package receipt: {}",
        files::public_path(p).display()
    );
    let mut bytes = serde_json::to_vec_pretty(v)?;
    bytes.push(b'\n');
    let mut f = tempfile::NamedTempFile::new_in(p.parent().context("Receipt parent")?)?;
    f.write_all(&bytes)?;
    f.as_file().sync_all()?;
    f.persist_noclobber(p)
        .map_err(|e| anyhow!("Cannot publish receipt: {}", e.error))?;
    let binding = check_ledger::bind_file(p)?;
    ensure!(
        binding["sha256"] == files::digest(&bytes),
        "Receipt changed"
    );
    Ok(binding)
}
fn valid_hash(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub fn package(
    source: &Path,
    destination: &Path,
    progress: impl FnMut(usize, usize, &str),
) -> Result<Value> {
    package_with_ocr(source, destination, None, progress)
}
pub fn package_with_ocr(
    source: &Path,
    destination: &Path,
    ocr_bundle: Option<&Path>,
    mut progress: impl FnMut(usize, usize, &str),
) -> Result<Value> {
    let source = dir(source, false)?;
    ensure!(
        !destination.exists() && !destination.is_symlink(),
        "Use a new bundle destination"
    );
    let parent = dir(
        destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
        true,
    )?;
    let destination = parent.join(destination.file_name().context("Bundle destination name")?);
    ensure!(
        SKILLS
            .iter()
            .all(|name| !destination.starts_with(source.join(name))),
        "Bundle cannot be inside an input skill"
    );
    let _lock = check_write::lock_target(&destination)?;
    let stage = tempfile::Builder::new()
        .prefix(".z2o-package-")
        .tempdir_in(&parent)?;
    let payload = stage.path().join("skills");
    fs::create_dir(&payload)?;
    for (i, name) in SKILLS.iter().enumerate() {
        let root = dir(&source.join(name), false)?;
        skill_header(&root, name, true)?;
        let m = scan(&root, true)?;
        let clean_files: FileMap = m
            .iter()
            .filter(|(p, _)| !disallowed_script_path(p))
            .map(|(p, r)| (p.clone(), r.clone()))
            .collect();
        let dest = payload.join(name);
        fs::create_dir(&dest)?;
        copy_map(&root, &dest, &clean_files)?;
        skill_header(&dest, name, true)?;
        ensure!(scan(&root, true)? == m, "Skill changed during packaging");
        progress(i + 1, SKILLS.len(), "stage rust skill bundle");
    }
    let exe = files::canonical(&std::env::current_exe()?)?;
    let target = payload.join(exe_relative());
    let executable = record(&exe)?;
    ensure!(
        executable["size"].as_u64().is_some_and(|n| n > 0),
        "Missing actual executable"
    );
    copy_file(&exe, &target, &executable)?;
    let bridge = crate::pdf_native_backends::bridge_path()?;
    if bridge.try_exists()? {
        let source = bridge.parent().context("Missing native PDF runtime directory")?;
        let pdf = scan(source, false)?;
        let destination = payload.join(pdf_relative());
        fs::create_dir(&destination)?;
        copy_map(source, &destination, &pdf)?;
        ensure!(scan(source, false)? == pdf, "Native PDF runtime changed during packaging");
    }
    #[cfg(unix)]
    ensure!(
        executable["executable"] == true,
        "Packaged binary is not executable"
    );
    let mut ocr_bundled = false;
    let mut ocr_manifest_sha256 = Value::Null;
    if let Some(ocr_dir) = ocr_bundle {
        let (ocr_manifest_path, ocr_sha, ocr_raw, ocr_assets) =
            crate::ocr_backend::verify_package_directory(ocr_dir)?;
        let ocr_dest = payload.join(ocr_relative());
        fs::create_dir_all(&ocr_dest)?;
        for (rel_name,bound) in &ocr_assets{
            let src_file=path(&bound["path"])?;
            let expected_rec=record(&src_file)?;
            ensure!(expected_rec["sha256"]==bound["sha256"],"OCR bundle asset hash changed during packaging: {rel_name}");
            copy_file(&src_file,&ocr_dest.join(relative(rel_name)?),&expected_rec)?;
        }
        ensure!(files::digest(&ocr_raw)==ocr_sha,"OCR manifest digest mismatch during packaging");
        {
            let mut f=fs::OpenOptions::new().write(true).create_new(true).open(ocr_dest.join("package.json"))?;
            f.write_all(&ocr_raw)?;f.sync_all()?;
        }
        {
            let mut f=fs::OpenOptions::new().write(true).create_new(true).open(ocr_dest.join("package.sha256"))?;
            f.write_all(format!("{ocr_sha}\n").as_bytes())?;f.sync_all()?;
        }
        ensure!(check_ledger::bind_file(&ocr_manifest_path)?["sha256"]==ocr_sha,"Source OCR manifest changed during packaging");
        ocr_bundled=true;
        ocr_manifest_sha256=json!(ocr_sha);
    }
    let payload_files=scan(&payload,false)?;
    ensure!(payload_files.keys().all(|p|!disallowed_script_path(p)),"Disallowed script file in skill payload");
    let includes_bootstrap=payload_files.contains_key("literature-zotero2obsidian/scripts/ensure-runtime.ps1") || payload_files.contains_key("literature-zotero2obsidian/scripts/ensure-runtime.sh");
    let manifest=json!({"schema_version":1,"bundle_kind":"rust_skill_bundle","qualified":true,
        "version":format!("v{ENGINE_VERSION}"),"engine_version":ENGINE_VERSION,"platform":std::env::consts::OS,"architecture":std::env::consts::ARCH,
        "skills":SKILLS,"runtime":exe_relative(),"ocr_bundled":ocr_bundled,"ocr_manifest_sha256":ocr_manifest_sha256,
        "files":payload_files,"script_files_included":includes_bootstrap,"boundary":BOUNDARY});
    let m=json_new(&stage.path().join("package.json"),&manifest)?;
    ensure!(!destination.exists()&&!destination.is_symlink(),"Bundle destination appeared during preparation");
    fs::rename(stage.path(),&destination).context("Cannot publish bundle directory")?;
    let p=destination.join("package.json");
    let checked=load_bundle(&p,m["sha256"].as_str().unwrap())?;
    ensure!(checked.files==payload_files,"Published bundle differs");
    Ok(json!({"package_manifest":checked.binding,"package_root":path_text(&destination)?,"file_count":payload_files.len(),
        "skill_count":SKILLS.len(),"ocr_bundled":ocr_bundled,"ocr_manifest_sha256":ocr_manifest_sha256,"qualified":true,"boundary":BOUNDARY}))
}
struct Bundle{binding:Value,payload:PathBuf,files:FileMap}
fn load_manifest(manifest:&Path,expected:&str)->Result<(Value,FileMap)>{
    ensure!(valid_hash(expected),"Provide the independently trusted manifest SHA-256");
    let raw=read_small(manifest,32*1024*1024)?;
    ensure!(files::digest(&raw)==expected,"NATIVE_BUNDLE_MANIFEST_HASH_MISMATCH");
    let b=check_ledger::bind_file(manifest)?;ensure!(b["sha256"]==expected,"Bundle manifest changed");
    let v=crate::parse_json(std::str::from_utf8(&raw)?)?;
    ensure!(v["schema_version"].as_u64()==Some(1)&&v["bundle_kind"]=="rust_skill_bundle"&&v["qualified"]==true,
        "Expected explicit qualified Rust skill bundle");
    ensure!(v["platform"]==std::env::consts::OS&&v["architecture"]==std::env::consts::ARCH&&v["engine_version"]==ENGINE_VERSION,
        "Bundle architecture, platform or engine version mismatch");
    ensure!(v["skills"]==json!(SKILLS)&&v["runtime"]==exe_relative(),"Bundle skill scope or runtime differs");
    let table=v["files"].as_object().filter(|m|!m.is_empty()&&m.len()<=MAX_FILES).context("Bundle file list required")?;
    let includes_bootstrap=table.contains_key("literature-zotero2obsidian/scripts/ensure-runtime.ps1") || table.contains_key("literature-zotero2obsidian/scripts/ensure-runtime.sh");
    ensure!(v["script_files_included"]==includes_bootstrap,"Bundle bootstrap scripts differ from manifest");
    let mut total=0u64;let mut aliases=BTreeSet::new();let mut expected_files=BTreeMap::new();
    for(name,r)in table{
        relative(name)?;let skill=name.split('/').next().unwrap();
        ensure!(SKILLS.contains(&skill)&&name.contains('/'),"Unexpected bundle file");
        ensure!(!disallowed_script_path(name),"BUNDLE_DISALLOWED_SCRIPT_FILE: {name}");
        ensure!(aliases.insert(portable_key(name)),"Ambiguous bundle filename");
        ensure!(r.as_object().is_some_and(|m|m.len()==3)&&r["sha256"].as_str().is_some_and(valid_hash)&&r["executable"].is_boolean(),"Invalid resource binding");
        total=total.checked_add(r["size"].as_u64().context("Bundle file size")?).context("Bundle size overflow")?;
        ensure!(total<=MAX_TOTAL,"Bundle exceeds byte budget");expected_files.insert(name.clone(),r.clone());
    }
    for name in SKILLS{ensure!(expected_files.contains_key(&format!("{name}/SKILL.md")),"Missing skill manifest");}
    for(name,_)in skill_tables(&expected_files){ensure!(!name.starts_with(&format!("{}/{STAGED}/",SKILLS[0])),"Staged runtime leaked into a skill file list: {name}");}
    let runtime=expected_files.get(&exe_relative()).context("Missing bundled runtime")?;
    ensure!(runtime["sha256"]==files::snapshot(&std::env::current_exe()?)?["sha256"],"Run the exact executable bound by this package");
    #[cfg(unix)]ensure!(runtime["executable"]==true,"Bundle runtime executable bit missing");
    Ok((b,expected_files))
}
fn load_bundle(manifest:&Path,expected:&str)->Result<Bundle>{
    let (b,expected_files)=load_manifest(manifest,expected)?;
    let root=path(&b["path"])?;
    let payload=dir(&root.parent().context("Bundle directory")?.join("skills"),false)?;
    for name in SKILLS{skill_header(&payload.join(name),name,true)?;}
    ensure!(scan(&payload,false)?==expected_files,"NATIVE_BUNDLE_FILE_MISMATCH: missing, added or changed asset");
    ensure!(check_ledger::bind_file(manifest)?==b,"Bundle manifest changed during verification");
    Ok(Bundle{binding:b,payload,files:expected_files})
}
pub fn inspect_bundle(manifest:&Path,expected:&str)->Result<Value>{
    let b=load_bundle(manifest,expected)?;
    let ocr_bundled=b.files.contains_key(&format!("{}/package.json",ocr_relative()));
    Ok(json!({"package_manifest":b.binding,"file_count":b.files.len(),"skill_count":SKILLS.len(),"ocr_bundled":ocr_bundled,"qualified":true,"boundary":BOUNDARY}))
}
fn skill_files(files:&FileMap,name:&str)->FileMap{
    // A skill installed by Magpie never contains `runtime/`; those files are
    // published into ~/.z2o by `publish_runtime`, not into the skill tree.
    let prefix=format!("{name}/");
    files.iter().filter_map(|(p,r)|p.strip_prefix(&prefix).filter(|x|!x.starts_with("runtime/")&&!x.starts_with(STAGED)).map(|x|(x.to_owned(),r.clone()))).collect()
}
fn skill_tables(files:&FileMap)->Vec<(String,FileMap)>{
    SKILLS.iter().map(|name|((*name).to_owned(),skill_files(files,name))).collect()
}
fn snapshot(p:&Path,name:&str)->Result<Option<FileMap>>{
    match fs::symlink_metadata(p){
        Ok(_)=>{let root=dir(p,false)?;skill_header(&root,name,false)?;Ok(Some(scan(&root,false)?))},
        Err(e) if e.kind()==io::ErrorKind::NotFound=>Ok(None),
        Err(e)=>Err(e.into()),
    }
}
/// Compare the installed candidate against its independently trusted manifest.
/// This does not require unpacked bundle contents. The runtime in `~/.z2o` is
/// checked against the manifest and published only when it is missing or stale;
/// a verified runtime is never rewritten.
pub fn verify_install(manifest:&Path,expected:&str,skills_root:&Path)->Result<Value>{
    let (binding,installed)=load_manifest(manifest,expected)?;
    let root=dir(&skills_base(skills_root)?,false)?;
    for name in SKILLS{
        let dir=dir(&root.join(name),false)?;
        ensure!(!dir.join("runtime").exists()&&!dir.join(STAGED).exists(),
            "NATIVE_INSTALLED_RUNTIME_PATH_MISMATCH: {name}/runtime must not exist; the runtime lives under ~/.z2o");
        ensure!(snapshot(&dir,name)?==Some(skill_files(&installed,name)),
            "NATIVE_INSTALLED_FILE_MISMATCH: missing, added or changed skill file in {name}");
    }
    ensure!(check_ledger::bind_file(manifest)?==binding,"Bundle manifest changed during verification");
    // The receipt is read-only evidence here: never publish or repair state
    // from `verify-install`. Report what is actually on disk.
    let (runtime_path,receipt)=runtime_receipt_for(&installed)?;
    // Report the number of skill files actually verified on disk, so callers can
    // assert the full payload was checked rather than trusting the manifest size.
    let file_count:usize=SKILLS.iter().map(|name|skill_files(&installed,name).len()).sum();
    Ok(json!({"schema_version":1,"status":"installed_candidate_files_verified","skills_root":path_text(&root)?,
        "package_manifest":binding,"runtime_path":path_text(&runtime_path)?,"runtime_receipt":receipt,
        "runtime_sha256":installed[&exe_relative()]["sha256"],"skill_count":SKILLS.len(),"file_count":file_count,
        "ocr_path":receipt["ocr_path"],"ocr_bundled":!receipt["ocr_path"].is_null(),"qualified":true,
        "boundary":"Read-only comparison of the installed skill files against this manifest, plus ensuring the packaged executable and OCR assets in ~/.z2o/runtime. Skill trees keep no runtime subtree; user state and runtime live under ~/.z2o."}))
}
pub fn install(manifest:&Path,expected:&str,skills_root:&Path,mut progress:impl FnMut(usize,usize,&str))->Result<Value>{
    let b=load_bundle(manifest,expected)?;
    let root=dir(&skills_base(skills_root)?,true)?;
    ensure!(!root.starts_with(&b.payload)&&!b.payload.starts_with(&root),"Install destination overlaps source bundle");
    // Migrate any legacy skill-local profile into ~/.z2o before touching the
    // skill tree. A migration failure aborts here, leaving the old skill (and
    // its legacy profile) intact and retryable rather than half-replaced.
    crate::user_profile::migrate_legacy(Some(&root))?;
    let _lock=check_write::lock_target(&root.join("rust-install"))?;
    let mut before=BTreeMap::new();let mut changed=vec![];let mut skipped=vec![];
    for &name in SKILLS{
        let old=snapshot(&root.join(name),name)?;
        if old.as_ref()==Some(&skill_files(&b.files,name)){skipped.push(name);}else{changed.push(name);}
        before.insert(name,old);
    }
    let stage=tempfile::Builder::new().prefix(".z2o-rust-stage-").tempdir_in(&root)?;
    let staged=stage.path().join("skills");fs::create_dir(&staged)?;
    for &name in &changed{
        let dst=staged.join(name);fs::create_dir(&dst)?;
        let input=dir(&b.payload.join(name),false)?;
        let expected_files=skill_files(&b.files,name);
        // Only skill files are staged: staged/ (runtime + OCR) is published to
        // ~/.z2o by publish_runtime before the skills are switched.
        copy_map(&input,&dst,&expected_files)?;
        ensure!(scan(&dst,false)?==expected_files,"Staged skill changed");
    }
    let now=load_bundle(manifest,expected)?;
    ensure!(now.binding==b.binding&&now.files==b.files,"Bundle changed during installation");
    for &name in SKILLS{ensure!(snapshot(&root.join(name),name)?==before[name],"Installed skill changed during preparation: {name}");}
    // Publish the runtime first so a failure here leaves the skill tree untouched.
    let (runtime,published)=publish_runtime(&b)?;
    // The published executable must still be the bytes this package bound.
    ensure!(files::snapshot(&runtime)?["sha256"]==b.files[&exe_relative()]["sha256"],
        "Published runtime changed before the skill switch");
    if let Some(p)=published["ocr_path"].as_str(){
        let store=crate::ocr_backend::verify_package_directory(Path::new(p)).map(|(_,s,_,_)|s).unwrap_or_default();
        ensure!(store==b.files[&format!("{}/package.json",ocr_relative())]["sha256"],
            "Published OCR package changed before the skill switch");
    }
    let mut result=Ok::<(),anyhow::Error>(());
    let mut recovery=None;
    if !changed.is_empty(){
        let backups=dir(&root.join(".z2o-backups"),true)?;
        let dir_=tempfile::Builder::new().prefix("native-").tempdir_in(&backups)?.keep();
        let previous=dir_.join("previous");let rejected=dir_.join("failed-new");
        fs::create_dir(&previous)?;fs::create_dir(&rejected)?;
        json_new(&dir_.join("plan.json"),&json!({"schema_version":1,"status":"prepared","package_manifest":b.binding,
            "root":path_text(&root)?,"changed":changed,"before":before,
            "after":changed.iter().map(|name|(*name,skill_files(&b.files,name))).collect::<BTreeMap<_,_>>(),
            "staging_directory":path_text(stage.path())?,"runtime_path":path_text(&runtime)?,
            "boundary":"Inspect actual target/preimage hashes before recovering an interrupted installation. Never overwrite locally modified files."}))?;
        let mut actions=Vec::<(&str,bool,bool)>::new();
        let outcome=(||->Result<()>{
            for(i,&name)in changed.iter().enumerate(){
                let target=root.join(name);ensure!(snapshot(&target,name)?==before[name],"Target changed: {name}");
                actions.push((name,false,false));
                if before[name].is_some(){fs::rename(&target,previous.join(name))?;actions.last_mut().unwrap().1=true;}
                ensure!(!target.exists()&&!target.is_symlink(),"Unexpected installation target");
                fs::rename(staged.join(name),&target)?;actions.last_mut().unwrap().2=true;
                ensure!(snapshot(&target,name)?==Some(skill_files(&b.files,name)),"Published skill differs");
                progress(i+1,changed.len(),"install native skill");
            }
            for &name in SKILLS{ensure!(snapshot(&root.join(name),name)?==Some(skill_files(&b.files,name)),"Final install verification differs: {name}");}
            Ok(())
        })();
        if let Err(e)=outcome{
            let mut rollback=vec![];
            for (name,old,new) in actions.into_iter().rev(){
                let target=root.join(name);
                let r=(||->Result<()>{
                    if new{
                        ensure!(snapshot(&target,name)?==Some(skill_files(&b.files,name)),"Installed files changed; preserve them");
                        fs::rename(&target,rejected.join(name))?;
                    }
                    if old{ensure!(!target.exists()&&!target.is_symlink(),"Target appeared; preserve existing");fs::rename(previous.join(name),&target)?;}
                    Ok(())
                })();
                if let Err(e) = r {
                    rollback.push(format!("{name}: {}", files::error_text(&e)));
                }
            }
            let _ = json_new(
                &dir_.join("failed.json"),
                &json!({"error":files::error_text(&e),"rollback_errors":rollback}),
            );
            result=Err(anyhow!("Native installation failed: {e:#}; recovery evidence: {}; rollback errors: {rollback:?}",files::public_path(&dir_).display()));
        }
        recovery=Some(path_text(&dir_)?);
    }
    result?;
    let receipt=json!({"schema_version":1,"status":"completed_install","installed":changed,"skipped":skipped,
        "backup_root":recovery,"runtime_path":path_text(&runtime)?,"runtime_receipt":published,
        "package_manifest":b.binding,"ocr_bundled":!published["ocr_path"].is_null(),"qualified":true,
        "external_integrations":"not_installed_or_qualified","boundary":BOUNDARY});
    if let Some(dir)=recovery.as_deref(){
        json_new(&Path::new(dir).join("completed.json"),&receipt)?;
    }
    Ok(receipt)
}
