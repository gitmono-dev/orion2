//! Loopback control-plane skeleton.
//!
//! Business routes, process configuration, and `main` arrive in later cards.

#![deny(unsafe_code)]

#[cfg(test)]
mod tests {
    #[test]
    fn axum_ws_feature_is_enabled() {
        let manifest = include_str!("../Cargo.toml");
        assert!(
            manifest.contains("features = [\"ws\"]"),
            "orion-server must enable axum's ws feature"
        );
        let message = std::any::type_name::<axum::extract::ws::Message>();
        assert!(message.contains("Message"));
    }
}
