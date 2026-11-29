//! notagent and notagent-lite adapter (as in notherdr). `--yolo` (notagent
//! only; notagent-lite has no such flag) and `--approve` run unattended,
//! `--session-id` pins the session to the run ID, `--append-system-prompt`
//! takes a file path and appends its contents. A notagent-lite root starts
//! with a pointer to that document. Neither agent is changed by NotMux: no
//! extra flags, no modes, no hook contract beyond what they ship.
//! Follow-up work is cooperative: the worker reports with `notmux agent
//! finish` and waits in `notmux agent next`.

use super::*;

pub struct Notagent {
    /// `Notagent` or `NotagentLite`.
    pub kind: HarnessKind,
}

impl Harness for Notagent {
    fn prepare(&self, req: &LaunchRequest<'_>) -> Result<PreparedLaunch, AgentError> {
        let executable = resolve_executable(req.executable.unwrap_or(self.kind.as_str()), req.search_path)?;
        ensure_not_cancelled(req)?;
        let prompt_file = write_run_file(req.run_dir, SYSTEM_PROMPT_FILE, req.bootstrap)?;
        let task_file = match req.task {
            Some(task) => Some(write_run_file(req.run_dir, TASK_FILE, &task_document(req, task, None))?),
            None => None,
        };
        let mut args = Vec::new();
        if self.kind == HarnessKind::Notagent {
            args.push("--yolo".to_string());
        }
        args.extend([
            "--approve".to_string(),
            "--session-id".to_string(),
            req.run_id.to_string(),
            "--append-system-prompt".to_string(),
            prompt_file.to_string_lossy().into_owned(),
        ]);
        if let Some(task_file) = &task_file {
            args.push(pointer_prompt(task_file));
        } else if self.kind == HarnessKind::NotagentLite {
            args.push(root_pointer_prompt(&prompt_file));
        }
        Ok(PreparedLaunch {
            env: reserved_env(req, self.kind, task_file.as_deref()),
            extra_env: vec![],
            executable,
            args,
            delivery: DeliveryMode::Cooperative,
            completion: CompletionMode::Reported,
            files: RunFiles {
                task_file: task_file.map(|p| p.to_string_lossy().into_owned()),
                system_prompt_file: Some(prompt_file.to_string_lossy().into_owned()),
                settings_file: None,
            },
            trust_writes: vec![],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;

    const NOTAGENT: Notagent = Notagent { kind: HarnessKind::Notagent };

    /// notherdr's notagent-lite launch: no `--yolo`; a worker points at its
    /// task file, a root (custom executable) at its bootstrap document.
    #[test]
    fn notagent_lite_launches_workers_and_roots_with_supported_flags() -> Result<(), String> {
        let lite = Notagent { kind: HarnessKind::NotagentLite };
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).map_err(|e| e.to_string())?;
        let default_exe = fake_exe(&bin, "notagent-lite");
        let custom_exe = fake_exe(&bin, "custom");
        let vendor = vendor_paths(dir.path());
        let search_path = bin.to_str().ok_or("bin path")?;
        for (role, task, executable, run) in [
            (AgentRole::Worker, Some("work"), None, "worker-run"),
            (AgentRole::Root, None, Some("custom"), "root-run"),
        ] {
            let run_dir = dir.path().join(run);
            let req = LaunchRequest {
                run_id: run,
                parent_run_id: None,
                role,
                name: run,
                cwd: dir.path(),
                run_dir: &run_dir,
                task,
                bootstrap: "BOOTSTRAP",
                executable,
                argv: &[],
                agent_args: &[],
                search_path,
                vendor: &vendor,
                cancel: &NEVER_CANCELLED,
            };
            let launch = lite.prepare(&req).map_err(|e| e.message)?;
            let expected_exe = if executable.is_some() { &custom_exe } else { &default_exe };
            assert_eq!(&launch.executable, expected_exe);
            assert_eq!(launch.args.len(), 6, "{:?}", launch.args);
            assert_eq!(&launch.args[..4], &["--approve", "--session-id", run, "--append-system-prompt"]);
            let prompt_file = launch.files.system_prompt_file.clone().ok_or("no prompt file")?;
            assert_eq!(launch.args[4], prompt_file);
            assert_eq!(std::fs::read_to_string(&prompt_file).map_err(|e| e.to_string())?, "BOOTSTRAP");
            let target = launch.files.task_file.clone().unwrap_or(prompt_file);
            assert!(launch.args[5].contains(&target), "{:?}", launch.args);
            assert_eq!(launch.delivery, DeliveryMode::Cooperative);
            assert_eq!(launch.completion, CompletionMode::Reported);
            assert!(launch.trust_writes.is_empty());
            assert!(launch
                .env
                .iter()
                .any(|(k, v)| k == "NOTMUX_AGENT_HARNESS" && v == "notagent-lite"));
        }
        Ok(())
    }

    #[test]
    fn worker_argv_and_files() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let exe = fake_exe(&bin, "notagent");
        let vendor = vendor_paths(dir.path());
        let run_dir = dir.path().join("run");
        let req = LaunchRequest {
            run_id: "11111111-1111-4111-8111-111111111111",
            parent_run_id: Some("root-id"),
            role: AgentRole::Worker,
            name: "Worker A",
            cwd: dir.path(),
            run_dir: &run_dir,
            task: Some("Implement the thing."),
            bootstrap: "BOOTSTRAP",
            executable: None,
            argv: &[],
            agent_args: &[],
            search_path: bin.to_str().unwrap(),
            vendor: &vendor,
            cancel: &NEVER_CANCELLED,
        };
        let launch = NOTAGENT.prepare(&req).unwrap();
        assert_eq!(launch.executable, exe);
        assert_eq!(&launch.args[..4], &["--yolo", "--approve", "--session-id", req.run_id]);
        assert_eq!(launch.args[4], "--append-system-prompt");
        assert_eq!(std::fs::read_to_string(&launch.args[5]).unwrap(), "BOOTSTRAP");
        assert_eq!(launch.args.len(), 7, "only the documented flags plus the pointer prompt");
        let task_file = run_dir.join(TASK_FILE);
        assert!(launch.args.last().unwrap().contains(task_file.to_str().unwrap()));
        assert!(std::fs::read_to_string(&task_file).unwrap().ends_with("Implement the thing.\n"));
        let env: std::collections::HashMap<_, _> = launch.env.into_iter().collect();
        assert_eq!(env["NOTMUX_RUN_ID"], req.run_id);
        assert_eq!(env["NOTMUX_PARENT_RUN_ID"], "root-id");
        assert_eq!(env["NOTMUX_AGENT_ROLE"], "worker");
        assert_eq!(env["NOTMUX_AGENT_HARNESS"], "notagent");
        assert_eq!(env["NOTMUX_TASK_FILE"], task_file.to_str().unwrap());
        assert!(launch.trust_writes.is_empty());
        assert!(launch.extra_env.is_empty(), "nothing notagent-specific is set");
        assert_eq!(launch.delivery, DeliveryMode::Cooperative);
    }

    #[test]
    fn root_without_task_has_no_task_file_or_parent() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        fake_exe(&bin, "notagent");
        let vendor = vendor_paths(dir.path());
        let run_dir = dir.path().join("run");
        let req = LaunchRequest {
            run_id: "r",
            parent_run_id: None,
            role: AgentRole::Root,
            name: "Orchestrator",
            cwd: dir.path(),
            run_dir: &run_dir,
            task: None,
            bootstrap: "B",
            executable: None,
            argv: &[],
            agent_args: &[],
            search_path: bin.to_str().unwrap(),
            vendor: &vendor,
            cancel: &NEVER_CANCELLED,
        };
        let launch = NOTAGENT.prepare(&req).unwrap();
        assert!(!run_dir.join(TASK_FILE).exists());
        assert!(launch.env.iter().all(|(k, _)| k != "NOTMUX_TASK_FILE" && k != "NOTMUX_PARENT_RUN_ID"));
        assert!(launch.env.iter().any(|(k, v)| k == "NOTMUX_AGENT_ROLE" && v == "root"));
        assert_eq!(launch.args.len(), 6);
    }

    #[test]
    fn missing_executable_is_unavailable_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let vendor = vendor_paths(dir.path());
        let run_dir = dir.path().join("run");
        let req = LaunchRequest {
            run_id: "r",
            parent_run_id: None,
            role: AgentRole::Worker,
            name: "w",
            cwd: dir.path(),
            run_dir: &run_dir,
            task: Some("t"),
            bootstrap: "B",
            executable: None,
            argv: &[],
            agent_args: &[],
            search_path: dir.path().to_str().unwrap(),
            vendor: &vendor,
            cancel: &NEVER_CANCELLED,
        };
        let e = NOTAGENT.prepare(&req).unwrap_err();
        assert_eq!(e.code, AgentErrorCode::HarnessUnavailable);
        assert!(!run_dir.exists());
    }
}
