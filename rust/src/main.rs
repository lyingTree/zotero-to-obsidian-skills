use anyhow::{anyhow,ensure,Result};
use serde_json::json;
use std::{env,fs,io::{self,Read,Write},path::PathBuf,process::ExitCode};
use z2o_native::{describe,describe_operation,files,invoke,parse_json,path_text,pipeline,schema,ENGINE_VERSION,native_install,runtime_reports};

fn read_stdin(max_bytes:usize)->Result<String>{
    let mut buf=Vec::new();
    io::stdin().take((max_bytes as u64).saturating_add(1)).read_to_end(&mut buf)?;
    ensure!(buf.len()<=max_bytes,"stdin request exceeds {} byte budget",max_bytes);
    Ok(String::from_utf8(buf)?)
}

fn request_paths(args: impl Iterator<Item = std::ffi::OsString>) -> Result<(PathBuf, Option<PathBuf>)> {
    let mut args = args;
    let mut request = None;
    let mut output = None;
    while let Some(arg) = args.next() {
        let output_flag = matches!(arg.to_str(), Some("--output" | "-o"));
        let inline_output = arg.to_str().and_then(|value| value.strip_prefix("--output="));
        if output_flag || inline_output.is_some() {
            ensure!(output.is_none(), "duplicate --output flag");
            let path = if let Some(value) = inline_output {
                PathBuf::from(value)
            } else {
                PathBuf::from(args.next().ok_or_else(|| anyhow!("--output requires a destination file path"))?)
            };
            ensure!(!path.as_os_str().is_empty(), "--output requires a nonempty destination file path");
            output = Some(path);
        } else {
            ensure!(arg.to_str().is_none_or(|value| value == "-" || !value.starts_with('-')), "unexpected option; run `z2o --help` for usage");
            ensure!(request.is_none(), "unexpected positional argument; run `z2o --help` for usage");
            request = Some(PathBuf::from(arg));
        }
    }
    Ok((request.ok_or_else(|| anyhow!("request file or '-' (stdin) required; run `z2o --help`"))?, output))
}

fn request_output(result: serde_json::Value, output: Option<PathBuf>) -> Result<serde_json::Value> {
    let Some(path) = output else { return Ok(result) };
    let name = path.file_name().ok_or_else(|| anyhow!("--output requires a file name"))?;
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| std::path::Path::new("."));
    fs::create_dir_all(parent)?;
    let dest = files::canonical(parent)?.join(name);
    let mut bytes = serde_json::to_vec_pretty(&result)?;
    bytes.push(b'\n');
    pipeline::publish_replace(&dest, &bytes)?;
    Ok(json!({"schema_version":1,"status":"saved_output","output":{
        "path":path_text(&dest)?,"sha256":files::digest(&bytes),"bytes":bytes.len()}}))
}
fn usage_json()->serde_json::Value{
    json!({
        "schema_version":1,
        "engine":"rust",
        "version":format!("v{ENGINE_VERSION}"),
        "commands":{
            "describe":"z2o describe                  List runtime identity and all registered operation names",
            "describe_op":"z2o describe <operation>      Show positional args, kwargs, and request_template for one operation",
            "describe_all":"z2o describe --all            Include schemas for every registered operation",
            "stage":"z2o stage <workspace|preflight|prepare|prepare-item|assemble-source|finish-item|draft-from-tex|check|start-translation|translation-request|translation-batches|apply-translations|link-bibliography|verify-pair|clean-pages> ...",
            "stage_request":"z2o stage <request-stage> <request.json | -> [--output <response.json>]",
            "invoke_file":"z2o invoke <request.json> [--output <response.json>]     Execute an operation from a UTF-8 JSON file",
            "invoke_stdin":"z2o invoke - [--output <response.json>]                  Execute an operation reading UTF-8 JSON from stdin",
            "package":"z2o package <source_root> <destination> [--ocr-bundle <ocr_dir>]",
            "install":"z2o install <package.json> <trusted_sha256> <skills_root>",
            "verify_install":"z2o verify-install <package.json> <trusted_sha256> <skills_root>",
            "migrate_legacy":"z2o migrate-legacy [skill_root]     Move a legacy skill-local profile into ~/.z2o",
            "version":"z2o --version",
            "help":"z2o --help"
        },
        "example_request":{"schema_version":1,"operation":"zotero_local.search_items","args":["user",0,"topology"],"kwargs":{"limit":5}}
    })
}
fn invoke_help_json()->serde_json::Value{
    json!({
        "schema_version":1,
        "command":"z2o invoke <request.json | -> [--output <response.json>]",
        "stdin_supported":true,
        "output_flag":"--output <file> (or -o <file>) writes full pretty JSON to <file> and prints only a compact receipt to stdout.",
        "request_format":{"schema_version":1,"operation":"<registered operation name>","args":["<positional args...>"],"kwargs":{"<keyword arg>":"<value>"}},
        "discover_operations":"Run `z2o describe` for all operation names, or `z2o describe <operation>` for exact parameters."
    })
}
fn describe_help_json()->serde_json::Value{
    json!({
        "schema_version":1,
        "command":"z2o describe [operation | --all]",
        "modes":{
            "no_args":"Return runtime version, capabilities, and list of all registered operation names.",
            "<operation>":"Return summary, args, kwargs, and request_template for one operation.",
            "--all":"Return standard describe payload plus operation_schemas map for every operation."
        }
    })
}
fn run()->Result<serde_json::Value>{
    let mut args=env::args_os().skip(1);
    let cmd=args.next().ok_or_else(||anyhow!("use describe [operation|--all], invoke <request.json|->, package <source_root> <destination> [--ocr-bundle <ocr_dir>], install <package.json> <trusted_sha256> <skills_root>, verify-install <package.json> <trusted_sha256> <skills_root>, migrate-legacy [skill_root], --version, or --help"))?;
    match cmd.to_str(){
        Some("--help"|"-h"|"help")=>{
            ensure!(args.next().is_none(),"unexpected argument; run `z2o --help` for usage");
            Ok(usage_json())
        }
        Some("describe")=>{
            let Some(arg)=args.next() else {return Ok(describe());};
            ensure!(args.next().is_none(),"unexpected argument; usage: z2o describe [operation | --all]");
            match arg.to_str(){
                Some("--help"|"-h")=>Ok(describe_help_json()),
                Some("--all")=>{
                    let mut out=describe();
                    if let Some(m)=out.as_object_mut(){m.insert("operation_schemas".into(),schema::all_schemas());}
                    Ok(out)
                }
                Some(op)=>describe_operation(op),
                None=>Err(anyhow!("operation name must be valid UTF-8")),
            }
        }
        Some("stage") => {
            let action = args.next().ok_or_else(|| anyhow!("Stage name required"))?;
            let stage = action.to_str().ok_or_else(|| anyhow!("Stage name must be UTF-8"))?;
            if stage == "clean-pages" {
                let project = PathBuf::from(args.next().ok_or_else(|| anyhow!("Project root required"))?);
                let run = args.next().ok_or_else(|| anyhow!("Run identifier required"))?;
                let layout = PathBuf::from(args.next().ok_or_else(|| anyhow!("Layout manifest required"))?);
                let apply = match args.next() {
                    None => false,
                    Some(flag) if flag == "--apply" => true,
                    _ => return Err(anyhow!("Unknown cleanup argument")),
                };
                ensure!(args.next().is_none(), "Unexpected cleanup argument");
                return z2o_native::user_profile::clean_stage_pages(&project,
                    run.to_str().ok_or_else(|| anyhow!("Run identifier must be UTF-8"))?, &layout, apply);
            }
            if stage == "workspace" {
                let project = PathBuf::from(args.next().ok_or_else(|| anyhow!("Project root required"))?);
                let run = args.next().ok_or_else(|| anyhow!("Run identifier required"))?;
                let run = run.to_str().ok_or_else(|| anyhow!("Run identifier must be UTF-8"))?;
                let next = args.next();
                if next.as_deref().is_some_and(|arg| arg == "--paper") {
                    let year = args.next().and_then(|arg| arg.into_string().ok())
                        .ok_or_else(|| anyhow!("Paper year required"))?;
                    let author = args.next().and_then(|arg| arg.into_string().ok())
                        .ok_or_else(|| anyhow!("Paper first author required"))?;
                    let bucket = args.next().and_then(|arg| arg.into_string().ok())
                        .ok_or_else(|| anyhow!("Paper attachment bucket required"))?;
                    ensure!(args.next().is_none(), "Unexpected workspace argument");
                    return z2o_native::user_profile::create_paper_stage_workspace(&project, run, &year, &author, &bucket);
                }
                let existing = next.map(PathBuf::from);
                ensure!(args.next().is_none(), "Unexpected workspace argument");
                return z2o_native::user_profile::stage_workspace(&project, run, existing.as_deref());
            }
            let operation = match stage {
                "prepare-item" | "assemble-source" | "finish-item" | "translation-request" | "translation-batches" | "apply-translations" => None,
                "preflight" => Some("user_profile.preflight"),
                "prepare" => Some("prepare_source_inventory.prepare_paper"),
                "draft-from-tex" => Some("prepare_source_inventory.draft_from_tex"),
                "check" => Some("note_pipeline.process_markdown"),
                "start-translation" => Some("vault_publish.start_translation"),
                "link-bibliography" => Some("vault_library.match_zotero_catalogs"),
                "verify-pair" => Some("vault_publish.verify_bilingual_pair"),
                _ => return Err(anyhow!("Unknown stage: {stage}")),
            };
            let (file, output) = request_paths(args)?;
            let request = if file.as_os_str() == "-" {
                let request = parse_json(&read_stdin(64 * 1024 * 1024)?)?;
                ensure!(request.is_object(), "Expected a JSON object from stdin");
                request
            } else { pipeline::read_json(&file)? };
            let result = if let Some(operation) = operation {
                ensure!(request["operation"] == operation, "Request operation does not match stage");
                invoke(request)
            } else {
                match stage {
                    "prepare-item" => z2o_native::paper_item::prepare(&request),
                    "assemble-source" => z2o_native::paper_item::assemble_source(&request),
                    "finish-item" => z2o_native::paper_item::finish(&request),
                    "translation-request" => {
                        ensure!(request["schema_version"] == 1, "translation-request requires schema version 1");
                        z2o_native::paper_translation::run(&request, false)
                    }
                    _ => z2o_native::paper_translation::run(&request, stage == "apply-translations"),
                }
            }?;
            request_output(result, output)
        }
        Some("--version")=>{ensure!(args.next().is_none(),"unexpected argument");Ok(json!({"engine":"rust","version":format!("v{ENGINE_VERSION}"),"engine_version":ENGINE_VERSION}))}
        Some("verify-ocr-package")=>{
            let dir=PathBuf::from(args.next().ok_or_else(||anyhow!("Expected OCR directory"))?);
            ensure!(args.next().is_none() && dir.join("package.sha256").is_file(),"Expected sealed OCR directory");
            let digest=z2o_native::ocr_backend::verify_installed_package(&dir)?;
            Ok(json!({"sha256":digest}))
        }
        Some("package")=>{
            let rest:Vec<_>=args.collect();
            let mut pos:Vec<PathBuf>=Vec::new();
            let mut ocr_bundle:Option<PathBuf>=None;
            let mut i=0usize;
            while i<rest.len(){
                let cur=&rest[i];
                if cur.to_str()==Some("--ocr-bundle"){
                    ensure!(ocr_bundle.is_none(),"duplicate --ocr-bundle flag");
                    let val=rest.get(i+1).ok_or_else(||anyhow!("--ocr-bundle requires an OCR package directory"))?;
                    ocr_bundle=Some(PathBuf::from(val));
                    i+=2;
                    continue;
                }
                if let Some(val)=cur.to_str().and_then(|s|s.strip_prefix("--ocr-bundle=")){
                    ensure!(ocr_bundle.is_none(),"duplicate --ocr-bundle flag");
                    ensure!(!val.is_empty(),"--ocr-bundle requires a nonempty directory path");
                    ocr_bundle=Some(PathBuf::from(val));
                    i+=1;
                    continue;
                }
                ensure!(cur.to_str().is_none_or(|s|!s.starts_with('-')),"unexpected option in package; usage: z2o package <source_root> <destination> [--ocr-bundle <ocr_dir>]");
                pos.push(PathBuf::from(cur));
                i+=1;
            }
            ensure!(pos.len()==2,"usage: z2o package <source_root> <destination> [--ocr-bundle <ocr_dir>]");
            native_install::package_with_ocr(&pos[0],&pos[1],ocr_bundle.as_deref(),runtime_reports::progress_line)
        }
        Some("install"|"verify-install")=>{
            let manifest=PathBuf::from(args.next().ok_or_else(||anyhow!("package manifest required"))?);
            let sha=args.next().ok_or_else(||anyhow!("independently trusted manifest SHA-256 required"))?;
            let sha=sha.to_str().ok_or_else(||anyhow!("manifest hash must be ASCII"))?;
            let root=PathBuf::from(args.next().ok_or_else(||anyhow!("skills root required"))?);
            ensure!(args.next().is_none(),"unexpected argument");
            if cmd=="verify-install" {native_install::verify_install(&manifest,sha,&root)}
            else {native_install::install(&manifest,sha,&root,runtime_reports::progress_line)}
        }
        Some("migrate-legacy")=>{
            let root=args.next().map(PathBuf::from);
            ensure!(args.next().is_none(),"unexpected argument; usage: z2o migrate-legacy [skill_root]");
            z2o_native::user_profile::migrate_legacy(root.as_deref())
        }
        Some("ocr-provider-worker")=>{
            let p=PathBuf::from(args.next().ok_or_else(||anyhow!("worker request file required"))?);
            ensure!(args.next().is_none()&&fs::metadata(&p)?.len()<=2*1024*1024,"Invalid worker request");
            z2o_native::ocr_acceleration::worker(&parse_json(&fs::read_to_string(p)?)?)
        }
        Some("invoke")=>{
            let rest:Vec<_>=args.collect();
            if rest.is_empty(){
                return Err(anyhow!("request file or '-' (stdin) required; run `z2o invoke --help`"));
            }
            if rest.len()==1 && matches!(rest[0].to_str(),Some("--help"|"-h")){
                return Ok(invoke_help_json());
            }
            let (target, output_path) = request_paths(rest.into_iter())?;
            let text=if target.as_os_str()=="-"{
                read_stdin(64*1024*1024)?
            }else{
                fs::read_to_string(target)?
            };
            let result=invoke(parse_json(&text)?)?;
            request_output(result, output_path)
        }
        _=>Err(anyhow!("unsupported command; run `z2o --help` for usage"))
    }
}
fn main()->ExitCode{
    struct RuntimeTimer(std::time::Instant);
    impl Drop for RuntimeTimer {
        fn drop(&mut self) {
            let elapsed_ms = self.0.elapsed().as_millis();
            let _ = writeln!(io::stderr().lock(), "{{\"event\":\"z2o_elapsed\",\"elapsed_ms\":{elapsed_ms}}}");
        }
    }
    let _timer = RuntimeTimer(std::time::Instant::now());
    let result=run();
    match result{
        Ok(v)=>{
            let stdout=io::stdout();
            let mut out=stdout.lock();
            if serde_json::to_writer(&mut out,&v).is_err() || writeln!(out).is_err(){return ExitCode::FAILURE;}
            ExitCode::SUCCESS
        }
        Err(e) => {
            let stderr = io::stderr();
            let mut out = stderr.lock();
            let _ = serde_json::to_writer(
                &mut out,
                &json!({"schema_version":1,"error":"native_operation_failed","message":files::error_text(&e)}),
            );
            let _ = writeln!(out);
            ExitCode::FAILURE
        }
    }
}
