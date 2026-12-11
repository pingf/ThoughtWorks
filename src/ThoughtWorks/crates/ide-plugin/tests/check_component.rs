//! `PluginEngine::check_component` (what installing and `thoughtworks-plugin check`
//! run) refuses a component the IDE could not start: every import has to link
//! against the host, function by function, and the plugin world's exports have
//! to be there, not only the interface names and their API version.

use ide_plugin::PluginEngine;

fn check(wat: &str) -> Result<Option<semver::Version>, String> {
    let engine = PluginEngine::new().unwrap();
    let component = engine.compile_bytes(&wat::parse_str(wat).unwrap()).unwrap();
    engine.check_component(&component)
}

#[test]
fn components_the_host_cannot_link_are_refused() {
    let cases = [
        // As dengliu.gitlink 0.1.0 was: built from unreleased WIT that added functions under the same version.
        (
            "a function the host's interface lacks",
            r#"(component (import "openidea:plugin/ui@1.0.0" (instance
                (export "not-a-host-function" (func (param "text" string))))))"#,
            "not-a-host-function",
        ),
        (
            "a function with another signature",
            r#"(component (import "openidea:plugin/ui@1.0.0" (instance
                (export "show-notification" (func (param "title" string))))))"#,
            "show-notification",
        ),
        (
            "an interface the host lacks",
            r#"(component (import "openidea:plugin/clipboard@1.0.0" (instance
                (export "copy" (func (param "text" string))))))"#,
            "openidea:plugin/clipboard@1.0.0",
        ),
        ("no plugin exports", r#"(component (import "openidea:plugin/ui@1.0.0" (instance)))"#, "lifecycle"),
        (
            "a thoughtworks:plugin function the host lacks",
            r#"(component (import "thoughtworks:plugin/engine@2.0.0" (instance
                (export "not-a-host-function" (func (result string))))))"#,
            "not-a-host-function",
        ),
        (
            "a thoughtworks:plugin interface the host lacks",
            r#"(component (import "thoughtworks:plugin/nonexistent@2.0.0" (instance
                (export "ping" (func)))))"#,
            "thoughtworks:plugin/nonexistent@2.0.0",
        ),
    ];
    for (case, wat, names) in cases {
        let err = check(wat).expect_err(case);
        assert!(err.contains(names), "{case}: {err}");
        assert!(err.contains("update ThoughtWorks") && err.contains("rebuild"), "{case}: {err}");
    }

    // Newer ThoughtWorks minor or major is rejected cleanly by check_api before linking.
    let newer_minor = check(
        r#"(component (import "thoughtworks:plugin/engine@2.1.0" (instance
            (export "has-capability" (func (param "capability" string) (result bool))))))"#,
    )
    .expect_err("newer ThoughtWorks 2.1 minor must be rejected");
    assert!(newer_minor.contains("2.1") && newer_minor.contains("update ThoughtWorks"), "{newer_minor}");

    let newer_major = check(
        r#"(component (import "thoughtworks:plugin/engine@3.0.0" (instance
            (export "has-capability" (func (param "capability" string) (result bool))))))"#,
    )
    .expect_err("newer ThoughtWorks 3.0 major must be rejected");
    assert!(newer_major.contains("3.0") && newer_major.contains("update ThoughtWorks"), "{newer_major}");
}
