use orion_contracts::JwtClaims;
use orion_test_support::{InfraSession, encode_test_jwt};

const TEST_HMAC: &str = "orion2-test-only-jwt-hmac-secret-32b";

#[test]
fn encode_test_jwt_is_hs256_compact_jws() {
    let token = encode_test_jwt(TEST_HMAC, &JwtClaims::example(1_700_000_000)).expect("encode");
    let mut parts = token.split('.');
    let header = parts.next().expect("header");
    let payload = parts.next().expect("payload");
    let signature = parts.next().expect("signature");
    assert!(parts.next().is_none(), "compact JWS has three segments");
    assert!(!header.is_empty() && !payload.is_empty() && !signature.is_empty());
    let header_json = decode_base64url(header);
    assert!(
        header_json.contains("\"alg\":\"HS256\"") || header_json.contains("\"alg\": \"HS256\""),
        "header was {header_json}"
    );
}

#[test]
fn infra_session_debug_omits_hmac_secret() {
    let session = InfraSession::holding_hmac_secret(TEST_HMAC);
    assert_eq!(session.jwt_hmac_secret(), TEST_HMAC);
    let debug = format!("{session:?}");
    assert!(
        !debug.contains(TEST_HMAC),
        "Debug leaked HMAC secret: {debug}"
    );
    assert!(debug.contains("probe"));
}

#[test]
fn encode_test_jwt_rejects_short_secret() {
    let err = encode_test_jwt("short", &JwtClaims::example(1_700_000_000)).expect_err("short");
    assert!(err.to_string().contains("32"));
}

fn decode_base64url(input: &str) -> String {
    fn value(byte: u8) -> u8 {
        match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => panic!("header is not base64url: {byte}"),
        }
    }
    let bytes = input.as_bytes();
    let mut out = Vec::new();
    let mut index = 0;
    while index + 1 < bytes.len() {
        let remaining = bytes.len() - index;
        let b0 = value(bytes[index]);
        let b1 = value(bytes[index + 1]);
        out.push((b0 << 2) | (b1 >> 4));
        if remaining == 2 {
            break;
        }
        let b2 = value(bytes[index + 2]);
        out.push((b1 << 4) | (b2 >> 2));
        if remaining == 3 {
            break;
        }
        let b3 = value(bytes[index + 3]);
        out.push((b2 << 6) | b3);
        index += 4;
    }
    String::from_utf8(out).expect("header utf-8")
}
