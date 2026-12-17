use super::*;
use ed25519_dalek::{Signer, SigningKey};

// Test-only fixture. OpenSSL signed the exact bytes emitted by package_windows
// for four synthetic images, each containing its own filename.
const PIN: [u8; 32] = [
    98, 166, 17, 180, 114, 216, 155, 14, 95, 201, 60, 6, 155, 159, 112, 11, 76, 85, 45, 85, 188,
    14, 135, 181, 96, 8, 239, 23, 182, 178, 190, 190,
];
const OPENSSL_SIGNATURE: &str = "a6721e681abf1baebeee0ff2ea56017b3a9be3c212ba5fb895bf95db6440824821fb87eb346685fcbb607f8a4622e92ce01be04b7d44399819a3e84e2f329501";
const GENERATION: &str = "0222554974a6affbf1018e7093e03ae36af15f6db0c15d6d11428e316a299f8e";

fn fixture() -> String {
    include_str!("../../../../tests/fixtures/split-runtime-v1.json").replace("\r\n", "\n")
}

fn signed(json: &str) -> Result<VerifiedManifest> {
    let key = SigningKey::from_bytes(&[77; 32]);
    let sig = key.sign(json.as_bytes());
    VerifiedManifest::verify(json.as_bytes(), &sig.to_bytes(), &[PIN])
}

#[test]
fn package_writer_and_external_signature_agree_with_the_runtime() {
    let json = fixture();
    let signature = HEXLOWER.decode(OPENSSL_SIGNATURE.as_bytes()).unwrap();
    let package = VerifiedManifest::verify(json.as_bytes(), &signature, &[[0; 32], PIN]).unwrap();
    assert_eq!(package.generation(), GENERATION);
    assert_ne!(package.image(Role::Client), package.image(Role::Server));
    assert_eq!(Role::Client.filename(), "laztty.exe");
    assert_eq!(Role::Server.filename(), "laztty-server.exe");
    for (name, digest) in package.files() {
        assert_eq!(digest, HEXLOWER.encode(&Sha256::digest(name.as_bytes())));
    }
}

#[test]
fn no_trust_from_manifest_or_generation_alone() {
    let json = fixture();
    let signature = HEXLOWER.decode(OPENSSL_SIGNATURE.as_bytes()).unwrap();
    for pins in [&[][..], &[[0; 32]][..], &[[42; 32]][..]] {
        assert!(VerifiedManifest::verify(json.as_bytes(), &signature, pins).is_err());
    }
    for bad in [&[][..], &signature[..63], &[0; 64], &[0; 65]] {
        assert!(VerifiedManifest::verify(json.as_bytes(), bad, &[PIN]).is_err());
    }
    let changed_layout = json.trim_end();
    assert!(VerifiedManifest::verify(changed_layout.as_bytes(), &signature, &[PIN]).is_err());
    assert_eq!(signed(changed_layout).unwrap().generation(), GENERATION);
}

#[test]
fn generation_binds_order_and_every_image_but_not_json_layout() {
    let json = fixture();
    let original = signed(&json).unwrap();
    let fields: Vec<_> = json.trim().trim_matches(['{', '}']).rsplit(", ").collect();
    let reordered = format!("{{{}}}", fields.join(","));
    assert_ne!(json, reordered);
    assert_eq!(signed(&reordered).unwrap().generation(), GENERATION);
    for (_, digest) in original.files() {
        let changed = json.replace(digest, &"00".repeat(32));
        assert_ne!(signed(&changed).unwrap().generation(), GENERATION);
    }
    let swapped = json
        .replace("laztty.exe", "swap.exe")
        .replace("laztty-server.exe", "laztty.exe")
        .replace("swap.exe", "laztty-server.exe");
    let other = signed(&swapped).unwrap();
    assert_ne!(other.generation(), GENERATION);
    assert_eq!(other.image(Role::Server), original.image(Role::Client));
}

#[test]
fn reject_malformed_even_when_signed_by_the_test_key() {
    let json = fixture();
    let package = signed(&json).unwrap();
    let client = package.image(Role::Client);
    let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
    value.as_object_mut().unwrap().remove("laztty-server.exe");
    let positional = serde_json::json!([
        "laztty-split-v1",
        client,
        "01".repeat(32),
        "02".repeat(32),
        package.image(Role::Server)
    ]);
    for invalid in [
        value.to_string(),
        positional.to_string(),
        json.replacen('{', r#"{"format":"laztty-split-v1","#, 1),
        json.replacen('{', &format!(r#"{{"laztty.exe":"{client}","#), 1),
        json.replacen('{', r#"{"unexpected":false,"#, 1),
        json.replace("laztty-split-v1", "laztty-split-v2"),
        json.replace("laztty-server.exe", "laztty-view.exe"),
        json.replace("laztty-server.exe", "LAZTTY-SERVER.EXE"),
        json.replace(client, package.image(Role::Server)),
        json.replace(client, &client.to_uppercase()),
        json.replace(client, &"g".repeat(64)),
        json.replace(client, &client[..63]),
        json.replace(client, &"00".repeat(33)),
        format!("{json}{{}}"),
        format!("{json}{}", " ".repeat(4097 - json.len())),
    ] {
        assert!(
            signed(&invalid).is_err(),
            "unexpectedly accepted: {invalid}"
        );
    }
}
