//! An opt-in interchange with Kotlin AuthCrypto. Input/output must be synthetic test fixtures.
#[test]
fn kotlin_rust_account_envelope_interchange() {
    let key = (0u8..32).collect::<Vec<_>>();
    let plaintext = b"synthetic stage9 account snapshot";
    let blob = gateway::account::keys::seal(&key, plaintext).unwrap();
    assert_eq!(
        &**gateway::account::keys::open(&key, &blob).unwrap(),
        plaintext
    );
    let mut tampered = blob.clone();
    tampered[16] ^= 1;
    assert!(gateway::account::keys::open(&key, &tampered).is_err());
    assert!(gateway::account::keys::open(&[9; 32], &blob).is_err());
    if let Some(d) = std::env::var_os("STAGE9_SYNTHETIC_CRYPTO_DIR") {
        let d = std::path::PathBuf::from(d);
        let k = std::fs::read(d.join("kotlin-auth.blob")).unwrap();
        let p = std::fs::read(d.join("expected-plain.bin")).unwrap();
        assert_eq!(&**gateway::account::keys::open(&key, &k).unwrap(), &p);
        std::fs::write(
            d.join("rust-auth.blob"),
            gateway::account::keys::seal(&key, &p).unwrap(),
        )
        .unwrap();
    }
}

#[test]
fn kotlin_typed_snapshot_interchange() {
    let dir = std::env::var_os("STAGE9_SYNTHETIC_SNAPSHOT_DIR");
    let s = gateway::account::myts::Saved {
        token: "test-token".into(),
        username: "synthetic".into(),
        email: "example@fixture.invalid".into(),
        sync_key: Some("YWJj".into()),
        bookmark_key_error: Some("fixture".into()),
        voice_material: Some("signed fixture".into()),
        voice_material_error: Some("fixture voice".into()),
    };
    let own = serde_json::to_value(&s).unwrap();
    assert_eq!(own.as_object().unwrap().len(), 7);
    if let Some(d) = dir {
        let d = std::path::PathBuf::from(d);
        let key = (0u8..32).collect::<Vec<_>>();
        let sealed = std::fs::read(d.join("kotlin-snapshot.blob")).unwrap();
        let plain = gateway::account::keys::open(&key, &sealed).unwrap();
        let saved: gateway::account::myts::Saved = serde_json::from_slice(&plain).unwrap();
        assert!(saved.valid_shape());
        let out = serde_json::to_vec(&saved).unwrap();
        let expected: serde_json::Value =
            serde_json::from_slice(&std::fs::read(d.join("expected-snapshot.json")).unwrap())
                .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&out).unwrap(),
            expected
        );
        std::fs::write(
            d.join("rust-snapshot.blob"),
            gateway::account::keys::seal(&key, &out).unwrap(),
        )
        .unwrap();
    }
}
