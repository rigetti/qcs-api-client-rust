//! Verify how typed query parameters are serialized onto the wire.

use qcs_api_client_openapi::{
    apis::{configuration::Configuration, reservations_api},
    common::ClientConfiguration,
    common::configuration::{
        settings::AuthServer,
        tokens::{ExternallyManaged, OAuthSession},
    },
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Serve a single request on a local port, returning the base URL and a handle yielding the
/// request target (e.g. `/v1/path?query=value`).
async fn serve_once() -> (String, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = vec![0; 8192];
        let n = socket.read(&mut buf).await.unwrap();
        let request = String::from_utf8_lossy(&buf[..n]).into_owned();
        let _ = socket
            .write_all(b"HTTP/1.1 500 x\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
            .await;
        request
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .unwrap()
            .to_owned()
    });
    (base, handle)
}

/// A `Timestamp` query parameter must be sent as RFC 3339 (`T` separator, no spaces), which is
/// what the API requires. RFC 3339 offsets are normalized to `Z` because `jiff::Timestamp` carries no offset.
#[tokio::test]
async fn date_time_query_param_is_rfc3339() {
    let (base, handle) = serve_once().await;
    let configuration = Configuration::with_qcs_config(
        ClientConfiguration::builder()
            .api_url(base)
            .oauth_session(Some(OAuthSession::from_externally_managed(
                ExternallyManaged::from_sync(|_| Ok("fake-token".to_owned())),
                AuthServer::default(),
                None,
            )))
            .build()
            .unwrap(),
    );
    let start = "2026-10-23T04:55:36.460339+05:30"
        .parse::<jiff::Timestamp>()
        .unwrap();

    let _ = reservations_api::find_available_reservations(
        &configuration,
        "Ankaa-3",
        start,
        "1h",
        None,
        None,
    )
    .await;

    let target = handle.await.unwrap();
    let (_, query) = target.split_once('?').unwrap();
    let value = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("startTimeFrom="))
        .unwrap()
        .replace("%3A", ":")
        .replace("%2B", "+");
    let parsed = value
        .parse::<jiff::Timestamp>()
        .unwrap_or_else(|err| panic!("startTimeFrom {value:?} is not RFC 3339: {err}"));
    assert_eq!(value, "2026-10-22T23:25:36.460339Z");
    assert_eq!(parsed, start);
}

#[rstest::rstest]
#[case::utc_z("2026-10-22T23:25:36Z", "2026-10-22T23:25:36Z")]
#[case::fractional("2026-10-22T23:25:36.460339Z", "2026-10-22T23:25:36.460339Z")]
#[case::positive_offset("2026-10-23T04:55:36+05:30", "2026-10-22T23:25:36Z")]
#[case::negative_offset("2026-10-22T16:25:36.5-07:00", "2026-10-22T23:25:36.5Z")]
fn timestamp_fields_deserialize_offsets_and_serialize_as_z(
    #[case] input: &str,
    #[case] expected: &str,
) {
    let json = serde_json::json!({
        "id": 1,
        "accountId": "a",
        "accountType": "user",
        "createdTime": input,
        "endTime": input,
        "price": 0,
        "quantumProcessorId": "Ankaa-3",
        "startTime": input,
        "updatedTime": input,
        "userId": "u",
    });
    let reservation: qcs_api_client_openapi::models::Reservation =
        serde_json::from_value(json).unwrap();
    assert_eq!(
        reservation.start_time,
        expected.parse::<jiff::Timestamp>().unwrap()
    );
    let round_trip = serde_json::to_value(&reservation).unwrap();
    assert_eq!(round_trip["startTime"], expected);
    assert_eq!(round_trip["createdTime"], expected);
    assert_eq!(round_trip["endTime"], expected);
    assert_eq!(round_trip["updatedTime"], expected);
}

#[rstest::rstest]
#[case::space_separator("2026-10-22 23:25:36")]
#[case::garbage("not a date")]
#[case::bad_month("2026-13-01T00:00:00Z")]
#[case::missing_offset("2026-10-22T23:25:36")]
fn timestamp_fields_reject_invalid_input(#[case] input: &str) {
    let json = serde_json::json!({
        "id": 1,
        "accountId": "a",
        "accountType": "user",
        "createdTime": input,
        "endTime": "2026-10-22T23:25:36Z",
        "price": 0,
        "quantumProcessorId": "Ankaa-3",
        "startTime": "2026-10-22T23:25:36Z",
        "userId": "u",
    });
    assert!(serde_json::from_value::<qcs_api_client_openapi::models::Reservation>(json).is_err());
}
