use serde_json::{json,Value};
use std::{fs,path::{Path,PathBuf},process::{Command,Output}};
use z2o_native::{native_install::SKILLS,files,ENGINE_VERSION};
fn run(exe:&Path,args:&[&str])->Output{Command::new(exe).args(args).env("PATH","").output().unwrap()}
// Isolate ~/.z2o per test by pointing Z2O_HOME at a temp dir.
fn run_home(exe:&Path,args:&[&str],home:&Path)->Output{
    Command::new(exe).args(args).env("PATH","").env("Z2O_HOME",home).output().unwrap()
}
fn assert_plain_json_paths(bytes: &[u8]) {
    let prefix = br"\\\\?\\";
    assert!(!bytes.windows(prefix.len()).any(|window| window == prefix));
}

fn success_at(output: Output) -> Value {
    assert_plain_json_paths(&output.stdout);
    success(output)
}
fn success(output:Output)->Value{
    assert!(output.status.success(),"{}",String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).unwrap()
}
fn state_runtime(home:&Path)->PathBuf{
    // The installer names the target directory with the full build triple (the
    // same string the bootstrap scripts use), not ARCH-OS.
    home.join(".z2o").join("runtime").join(format!("v{ENGINE_VERSION}")).join(z2o_native::build_target())
}
fn path(p:&Path)->&str{p.to_str().unwrap()}
#[test]
fn corrupt_state_stops_migration_without_replacing_profile() {
    let temp = tempfile::tempdir().unwrap();
    let skill = temp.path().join("skill");
    fs::create_dir_all(skill.join("user")).unwrap();
    let state = temp.path().join(".z2o");
    fs::create_dir(&state).unwrap();
    let target = state.join("profile.json");
    fs::write(&target, b"{").unwrap();
    for legacy_present in [false, true] {
        if legacy_present {
            fs::write(
                skill.join("user/profile.json"),
                json!({"schema_version":1,"paths":{}}).to_string(),
            )
            .unwrap();
        }
        let result = run_home(
            Path::new(env!("CARGO_BIN_EXE_z2o")),
            &["migrate-legacy", path(&skill)],
            temp.path(),
        );
        assert!(!result.status.success());
        let error: Value =
            serde_json::from_slice(result.stderr.split(|&b| b == b'\n').next().unwrap()).unwrap();
        let message = error["message"].as_str().unwrap();
        assert!(
            message.contains(path(&target)) && message.contains("EOF"),
            "{message}"
        );
        assert_eq!(fs::read(&target).unwrap(), b"{");
    }
}

#[test]
fn actual_offline_install_reuse_backup_and_tamper_protection(){
    let root=tempfile::tempdir().unwrap();let base=root.path();let source=base.join("source");
    fs::create_dir(&source).unwrap();
    for &name in SKILLS{
        let p=source.join(name);fs::create_dir(&p).unwrap();
        fs::write(p.join("SKILL.md"),format!("---\nname: {name}\nversion: v{ENGINE_VERSION}\ndescription: test\n---\n\n# Actual source skill\n")).unwrap();
        fs::write(p.join("reference.py"),b"raise RuntimeError('must never execute')\n").unwrap();
        fs::create_dir(p.join("nested")).unwrap();
        fs::write(p.join("nested").join("reference.PYW"),b"legacy").unwrap();
        fs::write(p.join("nested").join("reference.pyi"),b"legacy stub").unwrap();
        fs::write(p.join("nested").join("reference.pyz"),b"legacy archive").unwrap();
        fs::write(p.join("nested").join("reference.PYD"),b"legacy extension").unwrap();
        fs::create_dir(p.join("__PYCACHE__")).unwrap();
        fs::write(p.join("__PYCACHE__").join("reference.PYC"),b"legacy cache").unwrap();
        fs::write(p.join("nested").join("reference.md"),b"Keep documentation").unwrap();
    }
    let legacy=source.join(SKILLS[0]).join("runtime");
    fs::create_dir(&legacy).unwrap();
    fs::write(legacy.join("old-runtime"),b"legacy").unwrap();
    let scripts=source.join(SKILLS[0]).join("scripts");
    fs::create_dir_all(&scripts).unwrap();
    for name in ["ensure-runtime.ps1","ensure-runtime.sh"]{fs::write(scripts.join(name),b"bootstrap fixture").unwrap();}
    let exe=Path::new(env!("CARGO_BIN_EXE_z2o"));
    let bundle=base.join("bundle");let result=success(run(exe,&["package",path(&source),path(&bundle)]));
    assert_eq!(result["skill_count"],12);
    let manifest=bundle.join("package.json");
    let sha=files::snapshot(&manifest).unwrap()["sha256"].as_str().unwrap().to_owned();
    assert_eq!(result["package_manifest"]["sha256"],sha);
    let manifest_data:Value=serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    assert_eq!(manifest_data["script_files_included"],true);
    assert!(!bundle.join("skills").join(SKILLS[0]).join("runtime").exists());
    assert!(!manifest_data["files"].as_object().unwrap().keys().any(|key|key.starts_with(&format!("{}/runtime/",SKILLS[0]))));
    assert!(bundle.join("skills").join(SKILLS[0]).join("scripts/ensure-runtime.ps1").is_file());
    for &name in SKILLS{
        let skill=bundle.join("skills").join(name);
        assert!(!skill.join("reference.py").exists());
        assert!(!skill.join("nested").join("reference.PYW").exists());
        assert!(!skill.join("nested").join("reference.pyi").exists());
        assert!(!skill.join("nested").join("reference.pyz").exists());
        assert!(!skill.join("nested").join("reference.PYD").exists());
        assert!(!skill.join("__PYCACHE__").exists());
        assert_eq!(fs::read(skill.join("nested").join("reference.md")).unwrap(),b"Keep documentation");
        assert!(source.join(name).join("reference.py").is_file());
    }
    let installed=base.join("skills");fs::create_dir(&installed).unwrap();
    let home=base.join("home");fs::create_dir(&home).unwrap();
    let old=installed.join(SKILLS[0]);fs::create_dir(&old).unwrap();
    fs::write(old.join("SKILL.md"),format!("---\nname: {}\nversion: v0.1.0\ndescription: legacy\n---\n",SKILLS[0])).unwrap();
    fs::write(old.join("local-user-data.md"),b"Keep this original user data").unwrap();
    fs::write(old.join("reference.py"),b"Legacy user installation").unwrap();
    let receipt=success_at(run_home(exe,&["install",path(&manifest),&sha,path(&installed)],&home));
    assert_eq!(receipt["installed"].as_array().unwrap().len(),12);
    assert_eq!(receipt["qualified"],true);
    let backup=Path::new(receipt["backup_root"].as_str().unwrap());
    assert_eq!(fs::read(backup.join("previous").join(SKILLS[0]).join("local-user-data.md")).unwrap(),b"Keep this original user data");
    assert_eq!(fs::read(backup.join("previous").join(SKILLS[0]).join("reference.py")).unwrap(),b"Legacy user installation");
    for &name in SKILLS{
        assert_eq!(fs::read(installed.join(name).join("SKILL.md")).unwrap(),fs::read(source.join(name).join("SKILL.md")).unwrap());
        assert!(!installed.join(name).join("reference.py").exists());
        assert!(!installed.join(name).join("nested").join("reference.PYW").exists());
        // The skill tree keeps no runtime subtree; the executable lives in ~/.z2o.
        assert!(!installed.join(name).join("runtime").exists());
    }
    let installed_exe=state_runtime(&home).join(if cfg!(windows){"z2o.exe"}else{"z2o"});
    assert!(installed_exe.is_file());
    assert_eq!(fs::canonicalize(receipt["runtime_path"].as_str().unwrap()).unwrap(),fs::canonicalize(&installed_exe).unwrap());
    let desc=success(run(&installed_exe,&["describe"]));
    assert_eq!(desc["engine"],"rust");assert_eq!(desc["version"],format!("v{ENGINE_VERSION}"));
    let req=base.join("request.json");
    fs::write(&req,serde_json::to_vec(&json!({"schema_version":1,"operation":"deterministic_stage_checks.author_token","args":[["Smith","Jones"]]})).unwrap()).unwrap();
    assert_eq!(success(run(&installed_exe,&["invoke",path(&req)]))["result"],"Smith and Jones");
    let verified=success_at(run_home(&installed_exe,&["verify-install",path(&manifest),&sha,path(&installed)],&home));
    assert_eq!(verified["status"],"installed_candidate_files_verified");
    assert_eq!(verified["package_manifest"]["sha256"],sha);
    assert_eq!(verified["runtime_sha256"],manifest_data["files"][manifest_data["runtime"].as_str().unwrap()]["sha256"]);
    assert_eq!(verified["file_count"],manifest_data["files"].as_object().unwrap().keys().filter(|p|!p.contains("/staged/")).count());
    assert_eq!(verified["qualified"],true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Root may execute a file with only the other-execute bit set.
        // SAFETY: geteuid has no arguments or pointer preconditions.
        let mode=if unsafe {libc::geteuid()}==0 {0o644} else {0o641};
        fs::set_permissions(&installed_exe,fs::Permissions::from_mode(mode)).unwrap();
        assert!(!run_home(exe,&["verify-install",path(&manifest),&sha,path(&installed)],&home).status.success());
        success_at(run_home(exe,&["install",path(&manifest),&sha,path(&installed)],&home));
        assert!(run_home(&installed_exe,&["--version"],&home).status.success());
    }
    // A stale skill-local runtime subtree is rejected as a mismatched layout.
    let stray=installed.join(SKILLS[0]).join("runtime");fs::create_dir(&stray).unwrap();
    let stray_run=run_home(&installed_exe,&["verify-install",path(&manifest),&sha,path(&installed)],&home);
    assert!(!stray_run.status.success());
    assert!(String::from_utf8_lossy(&stray_run.stderr).contains("NATIVE_INSTALLED_RUNTIME_PATH_MISMATCH"));
    fs::remove_dir(&stray).unwrap();
    let resource=installed.join(SKILLS[1]).join("nested").join("reference.md");
    fs::write(&resource,b"Keep documentatioN").unwrap();
    let mismatch=run_home(&installed_exe,&["verify-install",path(&manifest),&sha,path(&installed)],&home);
    assert!(!mismatch.status.success());
    assert!(String::from_utf8_lossy(&mismatch.stderr).contains("NATIVE_INSTALLED_FILE_MISMATCH"));
    assert_eq!(fs::read_to_string(&resource).unwrap(),"Keep documentatioN");
    fs::write(&resource,b"Keep documentation").unwrap();
    let repeat=success_at(run_home(exe,&["install",path(&manifest),&sha,path(&installed)],&home));
    assert!(repeat["installed"].as_array().unwrap().is_empty());
    assert_eq!(repeat["skipped"].as_array().unwrap().len(),12);
    let untouched=fs::read(installed.join(SKILLS[0]).join("SKILL.md")).unwrap();
    fs::write(bundle.join("skills").join(SKILLS[0]).join("reference.py"),b"tampered").unwrap();
    assert!(!run_home(exe,&["install",path(&manifest),&sha,path(&installed)],&home).status.success());
    assert_eq!(fs::read(installed.join(SKILLS[0]).join("SKILL.md")).unwrap(),untouched);
    let moved=bundle.join("skills");let absent=bundle.join("unpacked-payload-moved");
    fs::rename(&moved,&absent).unwrap();
    let verify_op=json!({"schema_version":1,"operation":"native_runtime.verify_install","args":[manifest,sha,installed]});
    fs::write(&req,serde_json::to_vec(&verify_op).unwrap()).unwrap();
    let via_invoke=success_at(run_home(&installed_exe,&["invoke",path(&req)],&home));
    assert_eq!(via_invoke["result"],verified);
    fs::rename(&absent,&moved).unwrap();
    let injected=bundle.join("skills").join(SKILLS[0]).join("reference.py");
    let binding=files::snapshot(&injected).unwrap();
    let mut forged=manifest_data;
    forged["files"].as_object_mut().unwrap().insert(
        format!("{}/reference.py",SKILLS[0]),
        json!({"sha256":binding["sha256"],"size":binding["size"],"executable":false})
    );
    fs::write(&manifest,serde_json::to_vec(&forged).unwrap()).unwrap();
    let forged_sha=files::snapshot(&manifest).unwrap()["sha256"].as_str().unwrap().to_owned();
    let denied=base.join("denied-script-payload");
    let failure=run_home(exe,&["install",path(&manifest),&forged_sha,path(&denied)],&home);
    assert!(!failure.status.success());
    assert!(String::from_utf8_lossy(&failure.stderr).contains("BUNDLE_DISALLOWED_SCRIPT_FILE"));
    assert!(!denied.exists());
    let bad_root=base.join("should-not-exist");
    assert!(!run_home(exe,&["install",path(&manifest),&"0".repeat(64),path(&bad_root)],&home).status.success());
    assert!(!bad_root.exists());
}

#[test]
fn all_in_one_package_with_bundled_ocr_installs_discovers_and_detects_tamper(){
    let root=tempfile::tempdir().unwrap();let base=root.path();
    let source=base.join("source");fs::create_dir(&source).unwrap();
    for &name in SKILLS{
        let p=source.join(name);fs::create_dir(&p).unwrap();
        fs::write(p.join("SKILL.md"),format!("---\nname: {name}\nversion: v{ENGINE_VERSION}\ndescription: test\n---\n\n# Bundled test skill\n")).unwrap();
    }
    let ocr_dir=base.join("ocr-fixture");fs::create_dir(&ocr_dir).unwrap();
    let write_asset=|rel:&str,data:&[u8]|->Value{
        let p=ocr_dir.join(rel);
        fs::write(&p,data).unwrap();
        json!({"path":rel,"sha256":files::digest(data)})
    };
    let ocr_manifest=json!({
        "schema_version":1,
        "engine":"ppocr-v6",
        "runtime":{
            "platform":std::env::consts::OS,
            "architecture":std::env::consts::ARCH,
            "version":"1.32.0",
            "execution_provider":"CPUExecutionProvider",
            "file":write_asset("onnxruntime.bin",b"fixture-ort-runtime-bytes")
        },
        "profiles":{
            "medium":{
                "detector":write_asset("det.onnx",b"fixture-det-onnx"),
                "recognizer":write_asset("rec.onnx",b"fixture-rec-onnx"),
                "dictionary":write_asset("dict.txt",b"a\nb\nc\n")
            }
        },
        "auxiliary":{
            "layout":write_asset("layout.onnx",b"fixture-layout-onnx"),
            "orientation":write_asset("ori.onnx",b"fixture-ori-onnx"),
            "table_structure":{
                "architecture":"SLANet_plus",
                "model":write_asset("table.onnx",b"fixture-table-onnx"),
                "dictionary":write_asset("table_dict.txt",b"<td>\n</td>\n")
            }
        }
    });
    let ocr_bytes=serde_json::to_vec_pretty(&ocr_manifest).unwrap();
    let ocr_sha=files::digest(&ocr_bytes);
    fs::write(ocr_dir.join("package.json"),&ocr_bytes).unwrap();
    fs::write(ocr_dir.join("package.sha256"),format!("{ocr_sha}\n")).unwrap();

    let scripts=source.join(SKILLS[0]).join("scripts");
    fs::create_dir_all(&scripts).unwrap();
    for name in ["ensure-runtime.ps1","ensure-runtime.sh"]{fs::write(scripts.join(name),b"bootstrap fixture").unwrap();}
    let exe=Path::new(env!("CARGO_BIN_EXE_z2o"));
    let bundle=base.join("bundle");
    let pkg=success(run(exe,&["package",path(&source),path(&bundle),"--ocr-bundle",path(&ocr_dir)]));
    assert_eq!(pkg["ocr_bundled"],true);
    assert_eq!(pkg["ocr_manifest_sha256"],ocr_sha);
    let manifest=bundle.join("package.json");
    let sha=files::snapshot(&manifest).unwrap()["sha256"].as_str().unwrap().to_owned();

    let installed=base.join("skills");fs::create_dir(&installed).unwrap();
    let home=base.join("home");fs::create_dir(&home).unwrap();
    let receipt=success_at(run_home(exe,&["install",path(&manifest),&sha,path(&installed)],&home));
    assert_plain_json_paths(&fs::read(state_runtime(&home).join("runtime.json")).unwrap());
    assert_eq!(receipt["ocr_bundled"],true);

    let installed_exe=state_runtime(&home).join(if cfg!(windows){"z2o.exe"}else{"z2o"});
    assert!(installed_exe.is_file());
    assert!(!installed.join(SKILLS[0]).join("runtime").exists());
    let desc=success(run(&installed_exe,&["describe"]));
    assert_eq!(desc["ocr_backend"]["qualification"],"bundled_package");
    assert_eq!(desc["ocr_backend"]["bundled_status"]["available"],true);
    assert_eq!(desc["ocr_backend"]["bundled_status"]["source"],"exe_adjacent");
    assert_eq!(desc["ocr_backend"]["bundled_status"]["manifest_sha256"],ocr_sha);

    let verified=success_at(run_home(&installed_exe,&["verify-install",path(&manifest),&sha,path(&installed)],&home));
    assert_eq!(verified["ocr_bundled"],true);

    let extra=state_runtime(&home).join("ocr/unexpected.dll");
    fs::write(&extra,b"undeclared").unwrap();
    assert!(!run_home(exe,&["verify-install",path(&manifest),&sha,path(&installed)],&home).status.success());
    assert!(extra.is_file());
    success_at(run_home(exe,&["install",path(&manifest),&sha,path(&installed)],&home));
    assert!(!extra.exists());
    success_at(run_home(exe,&["verify-install",path(&manifest),&sha,path(&installed)],&home));
    let det=state_runtime(&home).join("ocr").join("det.onnx");
    fs::write(&det,b"tampered-det-onnx").unwrap();
    let mismatch=run_home(&installed_exe,&["verify-install",path(&manifest),&sha,path(&installed)],&home);
    assert!(!mismatch.status.success());
    assert!(String::from_utf8_lossy(&mismatch.stderr).contains("NATIVE_RUNTIME_OCR_MISMATCH"));
}

#[test]
fn repository_skill_entrypoints_are_rust_only(){
    let root=Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let repo_ver=fs::read_to_string(root.join("VERSION")).unwrap().trim().to_owned();
    assert_eq!(repo_ver,format!("v{ENGINE_VERSION}"));
    let guide=root.join("literature-zotero2obsidian").join("references").join("rust-entrypoints.md");
    let startup=fs::read_to_string(&guide).unwrap();
    assert!(startup.contains("## 启动") && startup.contains("ensure-runtime.ps1 -SkillFile") && startup.contains("bash ./scripts/ensure-runtime.sh"));
    for &name in SKILLS{
        let skill=fs::read_to_string(root.join(name).join("SKILL.md")).unwrap();
        let prefix=if name==SKILLS[0]{""}else{"../literature-zotero2obsidian/"};
        assert!(skill.contains(&format!("]({prefix}references/rust-entrypoints.md#启动)")));
        assert!(!skill.contains("z2o:first-run:"));
        assert!(skill.contains(&format!("version: {repo_ver}")),"missing version {repo_ver} in {name}");
        assert!(skill.contains("rust-entrypoints.md"),"missing rust entry guide: {name}");
        assert!(!skill.contains(".py)"),"legacy script link: {name}");
    }
}

#[cfg(windows)]
#[test]
fn migrate_from_junction_cwd_to_independent_home() {
    let scratch = tempfile::tempdir().unwrap();
    let skill = scratch.path().join("skill");
    let home = scratch.path().join("home");
    fs::create_dir_all(skill.join("user")).unwrap();
    fs::create_dir(&home).unwrap();
    let profile = serde_json::to_vec(&z2o_native::user_profile::defaults()).unwrap();
    fs::write(skill.join("user/profile.json"), &profile).unwrap();
    let created = Command::new("cmd.exe")
        .current_dir(scratch.path())
        .args(["/d", "/c", "mklink", "/J", "cwd", "skill"])
        .output()
        .unwrap();
    assert!(created.status.success(), "{created:?}");
    let result = success(
        Command::new(env!("CARGO_BIN_EXE_z2o"))
            .current_dir(scratch.path().join("cwd"))
            .env("Z2O_HOME", &home)
            .args(["migrate-legacy", "."])
            .output()
            .unwrap(),
    );
    assert_eq!(result["migrated"], true);
    assert_eq!(fs::read(home.join(".z2o/profile.json")).unwrap(), profile);
}

#[cfg(windows)]
#[test]
fn migrate_with_relative_drive_relative_and_long_homes() {
    use std::path::{Component, Prefix};

    let scratch = tempfile::tempdir().unwrap();
    let cwd = scratch.path();
    let skill = cwd.join("skill");
    fs::create_dir_all(skill.join("user")).unwrap();
    let profile = serde_json::to_vec(&z2o_native::user_profile::defaults()).unwrap();
    fs::write(skill.join("user/profile.json"), &profile).unwrap();
    let Some(Component::Prefix(prefix)) = cwd.components().next() else {
        panic!("expected a local scratch drive")
    };
    let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) = prefix.kind() else {
        panic!("expected a local scratch drive")
    };

    let migrate = |cwd: &Path, home: &Path| {
        Command::new(env!("CARGO_BIN_EXE_z2o"))
            .current_dir(cwd)
            .env("Z2O_HOME", home)
            .arg("migrate-legacy")
            .arg(&skill)
            .output()
            .unwrap()
    };
    let relative = PathBuf::from("relative-home");
    let drive_relative = PathBuf::from(format!("{}:drive-home", char::from(drive)));
    let mut long = cwd.to_owned();
    while long.as_os_str().len() + 81 < 371 {
        long.push("x".repeat(80));
    }
    long.push("y".repeat(370 - long.as_os_str().len()));
    assert_eq!(long.as_os_str().len(), 371);
    assert!(!long.to_string_lossy().starts_with(r"\\?\"));
    for (input, destination) in [
        (&relative, cwd.join(&relative)),
        (&drive_relative, cwd.join("drive-home")),
        (&long, long.clone()),
    ] {
        let result = success(migrate(cwd, input));
        assert_eq!(result["migrated"], true);
        assert_eq!(
            result["to"],
            destination
                .join(".z2o")
                .join("profile.json")
                .to_str()
                .unwrap()
        );
        assert_eq!(
            fs::read(destination.join(".z2o/profile.json")).unwrap(),
            profile
        );
    }

    // Use an empty disposable destination for the refusal checks.
    let redirected = cwd.join("redirected");
    fs::create_dir(&redirected).unwrap();
    let created = Command::new("cmd.exe")
        .current_dir(cwd)
        .args(["/d", "/c", "mklink", "/J", "alias", "redirected"])
        .output()
        .unwrap();
    assert!(created.status.success(), "{created:?}");
    for (work, home) in [
        (cwd.join("alias"), relative),
        (
            cwd.to_owned(),
            PathBuf::from(format!(r"\\?\{}\old\..\alias/child", cwd.display())),
        ),
        (
            cwd.to_owned(),
            cwd.join("alias").join(long.strip_prefix(cwd).unwrap()),
        ),
    ] {
        let result = migrate(&work, &home);
        assert!(!result.status.success());
        assert!(!String::from_utf8_lossy(&result.stderr).contains(r"\\?\"));
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("0xA0000003"),
            "{result:?}"
        );
        assert_eq!(fs::read_dir(&redirected).unwrap().count(), 0);
    }
}
