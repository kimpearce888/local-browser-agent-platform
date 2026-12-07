# Milestone 3 Acceptance Evidence (M3-08)

- **Gate:** `M3-08` — Milestone 3 acceptance: split-sandbox security,
  vaults, approval engine, ZDR forensics, workflows, multi-agent teams
- **Verified at:** 2026-12-07 on commit `81831ec` (+ the M3-08 gate
  tests) — every claim below is a NAMED, green test on `main`
- **Result:** all M3 criteria covered; **cargo test --workspace 406
  passed / 0 failed**, pytest **96 passed / 0 failed**, ruff clean,
  clippy `--workspace --all-targets -D warnings` = 0,
  `agent_status --strict` PASS
- **New gate tests (M3-08):**
  - `crates/storage/tests/zdr_forensics.rs` —
    `zdr_purge_and_maintenance_leave_the_secret_unrecoverable_from_raw_bytes`
    (WITH a positive control) +
    `zdr_temp_file_hygiene_sweeps_only_tmp_and_part_files`
  - `crates/teams/src/slots.rs` —
    `four_agent_concurrent_isolation` (real scheduler, real permits)

## 1. Secrets vault & canary (PSD §3.2, ADR-031/032)

| Property | Named evidence |
|---|---|
| AEAD file vault: wrong passphrase fails, tamper refused, fresh salt per save, magic+version enforced | `file_vault::tests::wrong_passphrase_is_an_aead_failure_not_a_panic`, `tampered_ciphertext_refused`, `roundtrip_and_fresh_salt_each_save`, `magic_and_version_enforced`, `empty_passphrase_refused_before_any_bytes_are_written` |
| Values never render (Debug/metadata), domain-bound access | `record::tests::debug_never_renders_the_value`, `metadata_carries_no_value`, `vault::tests::domain_bound_access_enforces_binding`, `create_list_delete_lifecycle_is_value_free_on_metadata` |
| TOTP real vectors (RFC 6238 SHA-1 + SHA-256), end-to-end via vault | `totp::tests::rfc6238_sha1_vectors`, `rfc6238_sha256_vectors`, `vault::tests::totp_end_to_end_through_the_vault` |
| External sources (1Password/Bitwarden op-refs) strict grammar + honest probe | `external::tests::op_ref_grammar_is_strict`, `cli_probe_names_the_reason_when_op_is_absent`, `source_registry_maps_names_and_refuses_unknowns` |
| **Canary**: boot installs redaction, scrubbing longest-first & counted, JSON scrubbed in place, clean text untouched | `canary::tests::scrubbing_is_longest_first_and_counted`, `json_payloads_are_scrubbed_in_place`, `clean_text_passes_through_with_zero_hits`, `empty_or_blank_configuration_is_refused`; api boot: `canary_boot::tests::boot_gets_or_creates_canary_and_installs_redactor` |
| Canary end-to-end: the canary value never reaches the durable DB | `crates/storage/tests/redaction_e2e.rs::canary_never_reaches_the_durable_db_file` |

## 2. Egress control & SSRF (PSD §3.3, ADR-033/034)

| Property | Named evidence |
|---|---|
| ALL private & cloud-metadata classes blocked by default | `egress::tests::all_private_and_metadata_classes_block_by_default` |
| IPv4-mapped IPv6 cannot smuggle private ranges | `egress::tests::mapped_ipv6_cannot_smuggle_private_v4` |
| Lookalike/empty hosts fail closed; telemetry vendors + subdomains denied | `egress::tests::empty_and_lookalike_hosts`, `telemetry_deny_list_blocks_vendors_and_subdomains` |
| **DNS-rebinding defense** at the validated gateway | `gateway::tests::resolve_validated_rebinding_defense` |
| Gateway: allowlist mode denies unknowns; telemetry deny-first; non-loopback/non-HTTP loopback ports refused; admin whitelist overrides class blocks; public allowed, private blocked | `gateway_e2e.rs::allowlist_mode_blocks_unlisted_domains`, `gateway::tests::telemetry_hosts_deny_first`, `loopback_host_port_rejects_non_http_and_non_loopback`, `admin_whitelist_overrides_class_block`, `public_domains_allowed_by_default_but_private_blocked` |
| Real-WS e2e over the proxy: CONNECT tunnel + absolute-form reach origins; telemetry/metadata/admin paths refused honestly | `gateway_e2e.rs::connect_tunnel_and_absolute_form_reach_the_origin`, `telemetry_and_metadata_and_admin_paths_are_refused_honestly`, `default_inference_routes_cover_the_three_local_servers` |

## 3. Sandbox & host-file escape (PSD §3.3, ADR-034/018)

| Property | Named evidence |
|---|---|
| Chromium flags: restricted mode refuses root, filters `--no-sandbox`, refuses userns without helper; TrustedHost is explicit | `sandbox::tests::chromium_restricted_refuses_root_and_filters_no_sandbox`, `chromium_restricted_refuses_restricted_userns_without_helper`, `chromium_trusted_host_is_explicit_and_adds_no_sandbox_for_root` |
| Forbidden-path audit: never points outside host facts; profile dir references refused | `sandbox::tests::forbidden_set_never_points_outside_host_facts`, `sandbox_e2e.rs::forbidden_audit_blocks_profile_dir_reference` |
| REPL plan: env scrubbed (bypass surface removed), private tmpfs in userns tier, audit refuses forbidden paths, executes with scrubbed env | `sandbox::tests::repl_plan_env_is_scrubbed`, `repl_plan_audit_refuses_forbidden_paths`, `repl_plan_tier_matches_helpers`, `sandbox_e2e.rs::repl_plan_executes_with_scrubbed_env_and_private_tmp`, `userns_tier_gives_private_tmpfs`, `userns_detection_matches_procfs` |
| Egress proxy env injected; non-loopback proxy refused | `sandbox_e2e.rs::egress_proxy_env_injected_and_non_loopback_refused` |
| Profile store: symlink escapes refused, dedicated user-data-dir | `browser-runtime::user_data_dir_is_dedicated_and_symlink_escapes_refused` |
| Worker contract: 3-key path-free `LBAP_SESSION_BROWSER_JSON` allowlist | `python/host_worker/browser_options.py` (M1-08, ADR-018; exercised by M1 gate leg `run.worker`) |

**Python-socket bypass honesty note:** the in-process guarantees are
the scrubbed REPL env + proxy env injection (tests above). Kernel-level
egress enforcement (netns/seccomp for raw sockets) is the host worker's
deployment contract and is OUT of process-test scope by design —
documented in ADR-034, not claimed as tested here.

## 4. ZDR forensics (PSD §3.4, ADR-037) — M3-08 gate

| Property | Named evidence |
|---|---|
| **Raw-byte forensic verdict**: secret inserted → POSITIVE CONTROL scan finds it in raw db files → purge (`DELETE` + `wal_checkpoint(TRUNCATE)` + `VACUUM`) + maintenance → scan of EVERY file in the db dir (db/-wal/-shm): ZERO byte-level hits; run id itself also unrecoverable | `zdr_forensics.rs::zdr_purge_and_maintenance_leave_the_secret_unrecoverable_from_raw_bytes` |
| Maintenance reports measurable facts (checkpoint not busy, freelist 0 after VACUUM, honest zeros for in-memory) | `storage::zdr::tests::maintenance_reports_measurable_facts`, `in_memory_db_reports_zero_wal_honestly` |
| Run-level purge: row + events removed (API + storage double check) | `runs::tests::zdr_purge_removes_row_and_events`, `zdr_forensics.rs` assertion `RunStore::get → None` |
| Temp hygiene: only `.tmp`/`.part` swept; real artifacts untouched | `zdr_forensics.rs::zdr_temp_file_hygiene_sweeps_only_tmp_and_part_files`, `storage::zdr::tests` (removed == 1) |
| Status endpoint = the measurable facts, not a disclaimer | `crates/api-server/src/zdr.rs` (`/api/v1/zdr/status`, `/api/v1/zdr/maintenance`) |

## 5. Approval engine & digest binding (PSD §3.5, ADR-035/036/037/038)

| Property | Named evidence |
|---|---|
| Digest binds kind + every salient field (money integer cents, explicit URLs) | `approvals::tests::digest_binds_kind_and_every_salient_field` |
| Consume: tamper/replay/non-grant refused; double-submit single-use | `approvals::tests::consume_verification_rejects_tamper_replay_and_nongrants`, api `v4_compat.rs` resume legs (`double_submit` refusal recorded in M3-05 evidence) |
| Payment thresholds fail closed; domain allow-list suffix-anchored fail-closed | `approvals::tests::payment_thresholds_fail_closed`, `domain_allow_list_is_suffix_anchored_and_fails_closed` |
| Canonical form order-insensitive | `approvals::tests::canonical_form_is_order_insensitive` |
| Workflows: decision walk parks at gates; `executeSteps` runs steps with real on_failure (`stop` = verbatim error + pinned cursor + later steps never ran; `continue` = failed outcome + walk on); approved step RUNS; digests stay grant-bound; wrong digest refuses before any execution | `workflow-engine execute::tests::stop_halts_at_the_failing_step_with_verbatim_error_and_pin_cursor`, `continue_records_failure_and_walks_to_completion`, `success_path_marks_auto_executed_and_keeps_digests`, `approval_gate_parks_even_with_a_runner`, `resume_executes_the_approved_step_then_walks`, `approved_step_failing_respects_that_steps_on_failure`, `wrong_digest_still_refused_by_resume_executed`, `execution_is_deterministic_for_the_same_runner`; api `execute_steps_runs_auto_steps_and_stops_on_failure_with_verbatim_error`, `execute_steps_success_completes_and_approved_step_runs_once` |
| Resume opens the NEXT gate (multi-gate drivable end to end) | api test `execute_steps_runs_auto_steps_and_stops_on_failure_with_verbatim_error` (two-gate, two-grant flow) |

## 6. Multi-agent teams: isolation & VRAM scheduling (PSD §3.6, ADR-039/040)

| Property | Named evidence |
|---|---|
| **Four-agent CONCURRENT isolation (M3-08 gate)**: wave-0's two agents on distinct (provider, model) keys admit CONCURRENTLY under a shared scheduler (per-key budget 1) — `tokio::join!`, real permits, real RAII; two racers on the SAME key → exactly one permit, one DEFER; four browser bindings unique `0..=3`; agent-a keeps ITS binding across waves; RAII release re-admits | `teams::slots::tests::four_agent_concurrent_isolation` |
| DAG contract: closure, single producer per artifact, waves topological, cycles never produce waves | `spec::tests::artifact_contract_enforces_closure_and_single_producer`, `valid_team_passes_and_waves_are_topological`, `cyclic_team_never_produces_waves`, `validation_reports_every_problem_at_once` |
| Wave plan: bindings unique & sorted; concurrent agents per wave; agent keeps its binding | `slots::tests::bindings_are_unique_and_sorted_and_waves_carry_concurrent_agents` |
| End-to-end: create → execute → complete consumes the DAG + ledger | api `teams::tests::create_execute_complete_consumes_the_dag_and_ledger` |
| Tick: admits ready tasks, completes, advances, ledger provenance; saturated slot → DEFERRED (never fails, runner never fired); runner failure → verbatim reason + TeamTaskFailed | api `teams::tests::tick_admits_ready_tasks_completes_them_and_advances_the_dag`, `tick_defers_when_the_slot_is_saturated_and_fails_on_verbatim_errors` |
| Non-blocking admission twin (`try_acquire_among`): never blocks (timeout-wrapped), loaded-first, RAII readmit | `slot_scheduler::tests::try_acquire_among_never_blocks_and_holds_loaded_first` |
| Blocking scheduler: per-(provider,model) semaphores, loaded-first `acquire_among` | `slot_scheduler_admits_wave_agents_per_model_slots` (api), `agent-runtime` scheduler tests |

## 7. Gate summary

```
cargo fmt --all -- --check        ok
cargo clippy -D warnings          0 errors (workspace, all targets)
cargo test --workspace            406 passed, 0 failed (+3 vs M3-07)
uv run --frozen pytest            96 passed
uv run --frozen ruff check .      All checks passed
agent_status.py --strict          PASSED
```

Milestone 3 evidence chain: ADR-031…ADR-040, each with named tests on
`main`. The two NEW gate tests close the last two "documented but not
proven at the byte/concurrency level" items: ZDR's raw-byte
unrecoverability (with a positive control proving the scanner works)
and four-agent concurrent isolation under a shared VRAM scheduler.
