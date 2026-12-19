// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]

use nixos_configuration::{
    check_state_version, parse_assignments, parse_value, NixValue, StateVersionStatus,
    LATEST_STATE_VERSION,
};

#[test]
fn parses_nix_values_assignments_and_state_version() {
    // Arrange
    let src = "services.openssh.enable = true;\nnetworking.hostName = \"sigmaos\";\n";

    // Act
    let assigns = parse_assignments(src);
    let b = parse_value("true");
    let status = check_state_version(LATEST_STATE_VERSION);

    // Assert
    assert!(matches!(b, NixValue::Bool(true)));
    assert_eq!(assigns.len(), 2);
    assert_eq!(status, StateVersionStatus::Ok);
}
