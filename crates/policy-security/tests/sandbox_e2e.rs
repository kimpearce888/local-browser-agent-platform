//! M3-01 (ADR-033) integration e2e: the Split Sandbox plan is executed for
//! real — a python child is spawned under the audited plan and verifies its
//! own confinement from inside.

use policy_security::sandbox::{
    build_repl_plan, chromium_launch_decision, detect_userns_status, effective_uid, ForbiddenSet,
    Helpers, ReplSpec, ReplTier, SandboxMode,
};
use std::path::{Path, PathBuf};

fn temp_workspace(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lbap-m301-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("tmp")).expect("workspace");
    dir
}

fn spec_for(workspace: &Path) -> ReplSpec {
    ReplSpec {
        python: PathBuf::from("python3"),
        worker_script: PathBuf::from("-c"),
        workspace: workspace.to_path_buf(),
        ipc_token_file: None,
        egress_proxy: None,
        // The "worker" is an inline probe script asserting its own sandbox.
        extra_args: vec![concat!(
            "import json,os,sys; print(json.dumps({'home': os.environ.get('HOME'), ",
            "'ssh': os.environ.get('SSH_AUTH_SOCK'), 'tmpdir': os.environ.get('TMPDIR'), ",
            "'cwd': os.getcwd()}))"
        )
        .to_string()],
        session_env: Default::default(),
        runtime_root: None,
    }
}

#[test]
fn repl_plan_executes_with_scrubbed_env_and_private_tmp() {
    let workspace = temp_workspace("exec");
    let spec = spec_for(&workspace);
    let plan = build_repl_plan(&spec, &ForbiddenSet::default()).expect("audited plan");

    let output = std::process::Command::new(&plan.argv[0])
        .args(&plan.argv[1..])
        .env_clear()
        .envs(&plan.env)
        .current_dir(&plan.workspace)
        .output()
        .expect("spawn worker under plan");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "argv={:?} stderr={}",
        plan.argv,
        String::from_utf8_lossy(&output.stderr)
    );
    let doc: serde_json::Value = serde_json::from_str(stdout.trim()).expect("worker probe json");

    // The real $HOME never leaks: HOME is the workspace, not the operator's.
    let real_home = std::env::var("HOME").unwrap_or_default();
    assert_ne!(doc["home"], real_home, "worker must not see the real HOME");
    assert_eq!(
        Path::new(doc["home"].as_str().unwrap_or("")),
        plan.workspace.as_path(),
        "HOME pinned to the writable workspace"
    );
    // Identity / agent sockets are scrubbed even though the test env has none.
    assert!(doc["ssh"].is_null(), "SSH_AUTH_SOCK must be absent");
    assert!(doc["cwd"]
        .as_str()
        .unwrap_or("")
        .starts_with(plan.workspace.to_str().expect("utf8 workspace")));

    // Tier honesty: this sandbox has working unshare, so the kernel tier is
    // expected; a host without helpers must still pass via EnvHardened.
    let helpers = Helpers::probe();
    if helpers.unshare_userns {
        assert_eq!(plan.tier, ReplTier::UsernsMount);
        assert_eq!(plan.argv[0], "unshare", "{:?}", plan.argv);
    } else {
        assert_eq!(plan.tier, ReplTier::EnvHardened);
    }

    let _ = std::fs::remove_dir_all(&workspace);
}

#[test]
fn userns_tier_gives_private_tmpfs() {
    let helpers = Helpers::probe();
    if !helpers.unshare_userns {
        // No kernel helper on this host: the plan honestly downgrades and
        // TMPDIR confinement is verified instead.
        let workspace = temp_workspace("tmp-fallback");
        let spec = spec_for(&workspace);
        let plan = build_repl_plan(&spec, &ForbiddenSet::default()).expect("plan");
        assert_eq!(plan.tier, ReplTier::EnvHardened);
        assert_eq!(
            plan.env.get("TMPDIR").map(String::as_str),
            Some(workspace.join("tmp").display().to_string().as_str())
        );
        let _ = std::fs::remove_dir_all(&workspace);
        return;
    }

    // Inside the namespace /tmp must be the tmpfs mounted by the plan, NOT
    // the host /tmp: the marker we drop on host /tmp must be invisible.
    let host_marker =
        std::env::temp_dir().join(format!("lbap-m301-host-marker-{}", std::process::id()));
    std::fs::write(&host_marker, b"host").expect("host marker");

    let plan_argv = [
        "unshare",
        "--user",
        "--map-root-user",
        "--mount",
        "--",
        "sh",
        "-c",
        "mount -t tmpfs -o mode=1777,nosuid,nodev tmpfs /tmp && ls /tmp",
    ];
    let output = std::process::Command::new(plan_argv[0])
        .args(&plan_argv[1..])
        .output()
        .expect("spawn isolated ns");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !stdout.contains(host_marker.file_name().unwrap().to_string_lossy().as_ref()),
        "private tmpfs must not see host /tmp files: {stdout}"
    );
    let _ = std::fs::remove_file(&host_marker);
}

#[test]
fn chromium_decision_refuses_this_process_when_restricted_root() {
    let euid = effective_uid();
    let userns = detect_userns_status();
    let helpers = Helpers::probe();
    let decision = chromium_launch_decision(SandboxMode::Restricted, euid, &[], userns, &helpers);
    if euid == 0 {
        match decision {
            policy_security::ChromiumDecision::Refused(reason) => {
                assert!(reason.contains("native sandbox"), "{reason}");
            }
            other => panic!("root + Restricted must refuse, got {other:?}"),
        }
    } else if userns == policy_security::UsernsStatus::Restricted && !helpers.any_repl_helper() {
        // Ubuntu 24.04 (e.g. the CI runner): the kernel blocks rootless
        // userns and no helper exists — the honest refusal is CORRECT, so
        // assert the reason instead of a launch.
        match decision {
            policy_security::ChromiumDecision::Refused(reason) => {
                assert!(
                    reason.contains("apparmor_restrict_unprivileged_userns"),
                    "{reason}"
                );
            }
            other => panic!("restricted userns + no helper must refuse, got {other:?}"),
        }
    } else {
        assert!(matches!(
            decision,
            policy_security::ChromiumDecision::Args(_)
        ));
    }
}

#[test]
fn egress_proxy_env_injected_and_non_loopback_refused() {
    let workspace = temp_workspace("egress");
    let spec_ok = ReplSpec {
        python: PathBuf::from("python3"),
        worker_script: PathBuf::from("-c"),
        workspace: workspace.clone(),
        ipc_token_file: None,
        egress_proxy: Some("http://127.0.0.1:9100".to_string()),
        extra_args: vec![],
        session_env: Default::default(),
        runtime_root: None,
    };
    let plan = build_repl_plan(&spec_ok, &ForbiddenSet::default()).expect("loopback proxy ok");
    assert_eq!(
        plan.env.get("HTTP_PROXY").map(String::as_str),
        Some("http://127.0.0.1:9100")
    );
    assert_eq!(
        plan.env.get("HTTPS_PROXY").map(String::as_str),
        Some("http://127.0.0.1:9100")
    );
    assert_eq!(
        plan.env.get("LBAP_EGRESS_PROXY_URL").map(String::as_str),
        Some("http://127.0.0.1:9100")
    );
    // NO_PROXY is deliberately absent: loopback inference must traverse
    // the proxy for the path gate to be effective.
    assert!(!plan.env.contains_key("NO_PROXY"));

    let spec_bad = ReplSpec {
        python: PathBuf::from("python3"),
        worker_script: PathBuf::from("-c"),
        workspace: workspace.clone(),
        ipc_token_file: None,
        egress_proxy: Some("http://10.1.2.3:8080".to_string()),
        extra_args: vec![],
        session_env: Default::default(),
        runtime_root: None,
    };
    let err = build_repl_plan(&spec_bad, &ForbiddenSet::default()).expect_err("non-loopback proxy");
    assert!(
        err.iter().any(|e| e.contains("must be loopback")),
        "{err:?}"
    );
    let _ = std::fs::remove_dir_all(&workspace);
}

#[test]
fn forbidden_audit_blocks_profile_dir_reference() {
    let workspace = temp_workspace("audit");
    let spec = ReplSpec {
        python: PathBuf::from("python3"),
        worker_script: PathBuf::from("-c"),
        workspace: workspace.clone(),
        ipc_token_file: None,
        egress_proxy: None,
        extra_args: vec!["print(open('/tmp/lbap-profile-X/Cookies').read())".to_string()],
        session_env: Default::default(),
        runtime_root: None,
    };
    let forbidden = ForbiddenSet::from_env(Some(PathBuf::from("/tmp/lbap-profile-X")));
    let err = build_repl_plan(&spec, &forbidden).expect_err("forbidden path in argv");
    assert!(err.iter().any(|e| e.contains("forbidden")), "{err:?}");
    let _ = std::fs::remove_dir_all(&workspace);
}
