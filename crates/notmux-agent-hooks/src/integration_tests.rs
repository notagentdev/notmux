use super::*;

#[test]
fn a_trial_states_how_far_the_hooks_are_in_place() -> Result<(), String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let agent_dir = dir.path().join("agent");
    std::fs::create_dir_all(&agent_dir).map_err(|e| e.to_string())?;

    // Nothing yet: the installer would write a new file.
    assert_eq!(trial(|| install_notagent_at(&agent_dir, "/opt/notmux")), IntegrationState::NotInstalled);
    assert!(!agent_dir.join("hooks.json").exists(), "a trial writes nothing");

    // Installed by this notmux: nothing to write.
    install_notagent_at(&agent_dir, "/opt/notmux")?;
    assert_eq!(trial(|| install_notagent_at(&agent_dir, "/opt/notmux")), IntegrationState::Current);

    // Installed by a notmux elsewhere: our hooks would be replaced.
    let before = std::fs::read_to_string(agent_dir.join("hooks.json")).map_err(|e| e.to_string())?;
    assert_eq!(trial(|| install_notagent_at(&agent_dir, "/elsewhere/notmux")), IntegrationState::Outdated);
    let after = std::fs::read_to_string(agent_dir.join("hooks.json")).map_err(|e| e.to_string())?;
    assert_eq!(before, after, "a trial writes nothing");
    Ok(())
}

#[test]
fn trial_states_follow_the_noted_writes() {
    assert_eq!(trial_state(Ok(()), &[]), IntegrationState::Current);
    assert_eq!(trial_state(Ok(()), &[false, true]), IntegrationState::Outdated);
    assert_eq!(trial_state(Ok(()), &[false]), IntegrationState::NotInstalled);
    assert_eq!(trial_state(Err("busy".into()), &[]), IntegrationState::NotInstalled);
}

#[test]
fn only_what_is_set_up_or_ours_needs_an_install() {
    let integration = |available, state| Integration { label: "x", available, state };
    assert!(integration(true, IntegrationState::NotInstalled).needs_install());
    assert!(integration(false, IntegrationState::Outdated).needs_install());
    assert!(!integration(false, IntegrationState::NotInstalled).needs_install());
    assert!(!integration(true, IntegrationState::Current).needs_install());
}
