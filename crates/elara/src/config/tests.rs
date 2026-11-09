use super::*;

#[test]
fn invalid_kdl_and_semantic_errors_reject_the_complete_candidate_with_locations() {
    for source in [
        "bindings { bind \"Super+Q\" { window.close; }",
        "pointer { edge-threshold 0; }",
        "keyboard { operation { fine-step -1; } }",
        "pointer { move-modifier \"Windows\"; }",
        "layout { default \"scrolling\"; }",
        "bindings { bind \"Super+Q\" { window.close wrong=#true; } }",
        "bindings { bind \"Super+Q\" { window.close; window.minimize; } }",
        "bindings { bind \"Super+Q\" { app.launch; } }",
        "bindings { bind \"Super+NotAKeysym\" { window.close; } }",
        "bindings { bind \"Super+Q\" { window.close; }; unbind \"Super+q\"; }",
        "pointer { move-modifier \"Super\"; }; pointer {}",
        "keyboard { operation { step 3; step 7; } }",
        "pointer { top-edge-maximize true; }",
        "bindings { bind \"Tab\" { focus.switch; } }",
    ] {
        let source = format!("// Configuration with a deliberate error\n{source}");
        let error = Settings::parse(Path::new("review.kdl"), &source).unwrap_err();
        assert_eq!(error.path, Path::new("review.kdl"));
        assert!(error.line >= 2 && error.column > 0, "{error}");
    }
}

#[test]
fn overrides_unbind_and_kdl_property_precedence_compile_into_one_binding_map() {
    let settings = Settings::parse(
        Path::new("review.kdl"),
        r#"
        bindings {
            unbind "Super+Q"
            bind "Ctrl+Q" { window.close; }
            bind "Super+H" { focus.direction direction="left" direction="right"; }
        }
        keyboard { operation { fine-step 3; } }
        pointer { top-edge-maximize #false; }
    "#,
    )
    .unwrap();
    assert!(
        !settings
            .bindings
            .contains_key(&Chord::parse("Super+Q").unwrap())
    );
    assert_eq!(
        settings.bindings[&Chord::parse("Ctrl+q").unwrap()],
        Action::Window(Shortcut::Close)
    );
    assert_eq!(
        settings.bindings[&Chord::parse("Super+h").unwrap()],
        Action::Window(Shortcut::Focus(Direction::Right))
    );
    assert_eq!(settings.steps.fine, 3);
    assert!(!settings.pointer.top_edge_maximize);
    // The published file and the startup defaults must describe the same profile.
    assert_eq!(
        Settings::parse(Path::new("defaults.kdl"), DEFAULT).unwrap(),
        Settings::defaults()
    );
}
