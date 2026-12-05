"""M1-08: supervisor browser options passthrough — the allowlist is the
PSD §4 split-sandbox law enforced at the worker boundary."""

import pytest
from test_agent_runner import FakeBrowser, FakeBrowserUse

from host_worker.agent_runner import AgentRunner, RunnerConfig
from host_worker.browser_options import (
    ALLOWED_BROWSER_OPTION_KEYS,
    BROWSER_OPTIONS_ENV,
    BrowserOptionsError,
    browser_options_from_env,
)


class TestBrowserOptionsFromEnv:
    def test_absent_and_empty_env_mean_no_options(self):
        assert browser_options_from_env({}) == {}
        assert browser_options_from_env({BROWSER_OPTIONS_ENV: "  "}) == {}

    def test_all_allowlisted_options_parse(self):
        options = browser_options_from_env(
            {
                BROWSER_OPTIONS_ENV: (
                    '{"allowed_domains": ["example.com"],'
                    ' "prohibited_domains": ["tracker.net"], "block_ip_addresses": true}'
                )
            }
        )
        assert options == {
            "allowed_domains": ["example.com"],
            "prohibited_domains": ["tracker.net"],
            "block_ip_addresses": True,
        }

    def test_keep_alive_has_its_own_channel(self):
        # Two channels for one knob collide at Browser construction.
        with pytest.raises(BrowserOptionsError) as exc:
            browser_options_from_env(
                {BROWSER_OPTIONS_ENV: '{"keep_alive": false}'}
            )
        assert "never worker-visible" in str(exc.value)

    def test_profile_paths_are_never_worker_visible(self):
        # PSD §4: profile directories, executables and process-local
        # control stay Rust-side. Leaking through this channel is a
        # split-sandbox violation, so the worker refuses to start.
        for forbidden in (
            '{"user_data_dir": "/home/z/.local/share/lbap/profiles/x"}',
            '{"executable_path": "/usr/bin/google-chrome"}',
            '{"local": true}',
            '{"cdp_url": "ws://127.0.0.1:9222"}',
        ):
            with pytest.raises(BrowserOptionsError) as exc:
                browser_options_from_env({BROWSER_OPTIONS_ENV: forbidden})
            assert "never worker-visible" in str(exc.value)

    def test_unknown_keys_and_bad_shapes_are_loud(self):
        with pytest.raises(BrowserOptionsError):
            browser_options_from_env({BROWSER_OPTIONS_ENV: '{"viewport": {"w": 1}}'})
        with pytest.raises(BrowserOptionsError):
            browser_options_from_env({BROWSER_OPTIONS_ENV: '{"keep_alive": "yes"}'})
        with pytest.raises(BrowserOptionsError):
            browser_options_from_env({BROWSER_OPTIONS_ENV: '{"allowed_domains": "x"}'})
        with pytest.raises(BrowserOptionsError):
            browser_options_from_env({BROWSER_OPTIONS_ENV: "[1,2]"})
        with pytest.raises(BrowserOptionsError):
            browser_options_from_env({BROWSER_OPTIONS_ENV: "{oops"})

    def test_allowlist_keys_are_path_free(self):
        # The law the tests above enforce, pinned as data: no key may be
        # or contain a filesystem path concept.
        assert "user_data_dir" not in ALLOWED_BROWSER_OPTION_KEYS
        assert "executable_path" not in ALLOWED_BROWSER_OPTION_KEYS


def test_runner_passes_options_to_browser_construction():
    bu = FakeBrowserUse()
    FakeBrowser.instances = 0

    def llm_factory():
        return object()

    config = RunnerConfig(
        cdp_url="ws://127.0.0.1:1",
        keep_alive=True,
        browser_options={"block_ip_addresses": True, "allowed_domains": ["example.com"]},
    )
    runner = AgentRunner(config, llm_factory, browser_use_module=bu)
    browser = runner.ensure_browser()
    assert browser.kwargs["cdp_url"] == "ws://127.0.0.1:1"
    assert browser.kwargs["keep_alive"] is True, "own channel wins"
    assert browser.kwargs["block_ip_addresses"] is True
    assert browser.kwargs["allowed_domains"] == ["example.com"]
