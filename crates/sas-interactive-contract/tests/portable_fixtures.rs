use sas_interactive_contract::{
    CONTRACT_VERSION_V1_DRAFT, ContainerLayout, ContractError, SasplayManifest,
};

#[test]
fn valid_portable_sasplay_fixtures_parse_and_validate() {
    let combat = include_str!("../../../fixtures/valid_combat_loop.sasplay.json");
    let m1 = SasplayManifest::parse_and_validate(combat).expect("valid_combat_loop");
    assert_eq!(m1.contract_version, CONTRACT_VERSION_V1_DRAFT);
    assert_eq!(m1.container_layout, Some(ContainerLayout::LooseFiles));
    assert_eq!(m1.themes.len(), 2);
    assert_eq!(m1.transitions.len(), 1);

    let bridge = include_str!("../../../fixtures/valid_interleaved_bridge.sasplay.json");
    let m2 = SasplayManifest::parse_and_validate(bridge).expect("valid_interleaved_bridge");
    assert_eq!(m2.container_layout, Some(ContainerLayout::InterleavedChunks));
    assert_eq!(m2.themes["intro"].meter.numerator, 7);
    assert_eq!(m2.transitions[0].length_ticks, Some(480));
}

#[test]
fn invalid_portable_sasplay_fixtures_fail_with_structured_errors() {
    let bad_ver = include_str!("../../../fixtures/invalid_bad_version.sasplay.json");
    assert!(matches!(
        SasplayManifest::parse_and_validate(bad_ver),
        Err(ContractError::UnsupportedVersion(ref v)) if v == "0.2.0-future"
    ));

    let missing_init =
        include_str!("../../../fixtures/invalid_missing_initial_theme.sasplay.json");
    assert!(matches!(
        SasplayManifest::parse_and_validate(missing_init),
        Err(ContractError::MissingInitialTheme(ref t)) if t == "nonexistent_theme"
    ));

    let dangling =
        include_str!("../../../fixtures/invalid_dangling_transition_bridge.sasplay.json");
    assert!(matches!(
        SasplayManifest::parse_and_validate(dangling),
        Err(ContractError::InvalidTransition { index: 0, .. })
    ));
}
