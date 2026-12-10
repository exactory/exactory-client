#[cfg(unix)]
mod unix_tests {
    use std::error::Error;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use exactory_agent::provider::{ModelProvider, SubprocessCliProvider};
    use tempfile::tempdir;

    fn write_executable_script(
        dir: &Path,
        name: &str,
        body: &str,
    ) -> Result<String, Box<dyn Error>> {
        let script_path = dir.join(name);
        fs::write(&script_path, format!("#!/bin/sh\n{body}\n"))?;
        let mut perms = fs::metadata(&script_path)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script_path, perms)?;
        Ok(script_path.to_string_lossy().into_owned())
    }

    #[tokio::test]
    async fn codex_cli_failure_reports_exit_code_and_prioritizes_quota_line()
    -> Result<(), Box<dyn Error>> {
        let dir = tempdir()?;
        let script = write_executable_script(
            dir.path(),
            "fake-codex",
            concat!(
                "cat >/dev/null\n",
                "printf 'WARNING: This thread is configured to ask a human for approval. %03000d\\n' 0 >&2\n",
                "echo \"ERROR: You've hit your usage limit. Try again later.\" >&2\n",
                "exit 1"
            ),
        )?;
        let provider = SubprocessCliProvider::new_codex("gpt-6-astra".into()).with_binary(script);
        let err = provider
            .generate_isolated_review_turn("system", "packet", &[])
            .await
            .err()
            .ok_or("expected codex failure")?;
        let rendered = err.to_string();
        assert!(rendered.contains("exit code 1"), "got: {rendered}");
        assert!(!rendered.contains("provider HTTP"), "got: {rendered}");
        assert!(rendered.contains("usage limit"), "got: {rendered}");
        Ok(())
    }

    #[tokio::test]
    async fn claude_cli_failure_captures_stdout_when_stderr_is_empty() -> Result<(), Box<dyn Error>>
    {
        let dir = tempdir()?;
        let script = write_executable_script(
            dir.path(),
            "fake-claude",
            concat!(
                "cat >/dev/null\n",
                "echo \"Claude Code can't use your Claude subscription because payment is past due.\"\n",
                "exit 1"
            ),
        )?;
        let provider = SubprocessCliProvider::new_claude("opus".into()).with_binary(script);
        let err = provider
            .generate_isolated_review_turn("system", "packet", &[])
            .await
            .err()
            .ok_or("expected claude failure")?;
        let rendered = err.to_string();
        assert!(rendered.contains("exit code 1"), "got: {rendered}");
        assert!(!rendered.contains("provider HTTP"), "got: {rendered}");
        assert!(rendered.contains("Claude subscription"), "got: {rendered}");
        Ok(())
    }

    #[tokio::test]
    async fn subprocess_failure_redacts_inline_bearer_and_api_keys() -> Result<(), Box<dyn Error>> {
        let dir = tempdir()?;
        let script = write_executable_script(
            dir.path(),
            "fake-secret",
            concat!(
                "cat >/dev/null\n",
                "echo \"ERROR: unauthorized Bearer sk-proj-supersecretvalue999 exk_live_abc123456\" >&2\n",
                "exit 1"
            ),
        )?;
        let provider = SubprocessCliProvider::new_claude("opus".into()).with_binary(script);
        let err = provider
            .generate_isolated_review_turn("system", "packet", &[])
            .await
            .err()
            .ok_or("expected auth failure")?;
        let rendered = err.to_string();
        assert!(
            !rendered.contains("sk-proj-supersecretvalue999"),
            "got: {rendered}"
        );
        assert!(!rendered.contains("exk_live_abc123456"), "got: {rendered}");
        Ok(())
    }
}
