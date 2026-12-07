//! Exponential backoff for use with QCS.
//!
//! This re-exports types from [`backon`](::backon) and provides a [`default_backoff`] function
//! to create a more useful default [`ExponentialBuilder`].
//!
//! [`ExponentialBuilder`] is cheaply `Clone`/`Copy`, so it can be stored and reused to
//! [`BackoffBuilder::build`] a fresh [`ExponentialBackoff`] iterator for each retry sequence.

use std::{error::Error as _, time::Duration};

use qcs_dependencies_client::http::StatusCode;

pub use ::backon::*;

/// Create a default [`ExponentialBuilder`] for use with QCS.
///
/// The built backoff will retry for up to 5 minutes, with a maximum interval of 30 seconds and
/// some randomized jitter.
#[allow(clippy::module_name_repetitions)]
#[must_use]
pub const fn default_backoff() -> ExponentialBuilder {
    ExponentialBuilder::new()
        .with_jitter()
        .with_min_delay(Duration::from_millis(500))
        .with_factor(1.5)
        .with_max_delay(Duration::from_secs(30))
        .with_total_delay(Some(Duration::from_secs(300)))
        .without_max_times()
}

/// Return `true` if the status code is one that could be retried.
#[must_use]
pub const fn status_code_is_retry(code: StatusCode) -> bool {
    matches!(
        code,
        StatusCode::SERVICE_UNAVAILABLE | StatusCode::BAD_GATEWAY | StatusCode::TOO_MANY_REQUESTS
    )
}

/// Return `Some` if the response specifies a `Retry-After` header or the provided `backoff` has
/// another backoff to try. If `None` is returned, the request should not be retried.
#[must_use]
pub fn duration_from_response(
    status: StatusCode,
    headers: &qcs_dependencies_client::http::HeaderMap,
    backoff: &mut ExponentialBackoff,
) -> Option<Duration> {
    use jiff::{Timestamp, fmt::rfc2822::DateTimeParser};

    static RFC_2822: DateTimeParser = DateTimeParser::new();

    if status_code_is_retry(status) {
        if let Some(value) = headers.get(qcs_dependencies_client::http::header::RETRY_AFTER)
            && let Ok(value) = value.to_str()
        {
            if let Ok(value) = value.parse::<u64>() {
                return Some(Duration::from_secs(value));
            } else if let Ok(date) = RFC_2822.parse_timestamp(value) {
                let duration = date.duration_since(Timestamp::now());
                let std_duration: Duration = duration.try_into().ok()?;
                return Some(std_duration);
            }
        }

        backoff.next()
    } else {
        None
    }
}

fn can_retry_method(method: &qcs_dependencies_client::http::Method) -> bool {
    // Safe means the method is essentially read-only (see https://datatracker.ietf.org/doc/html/rfc7231#section-4.2.1)
    // Idempotent means multiple identical requests have the same side-effects as a single one (see https://datatracker.ietf.org/doc/html/rfc7231#section-4.2.2)

    // Idempotent methods are defined as safe methods + PUT and DELETE.
    // Since we have some API endpoints using PUT and DELETE that are not idempotent, this function
    // currently returns just safe methods.

    method.is_safe()
}

/// Return `Some` if the error is one that makes sense to retry and `method` is one that indicates
/// it is safe to retry.
#[must_use]
pub fn duration_from_reqwest_error(
    method: &qcs_dependencies_client::http::Method,
    error: &qcs_dependencies_client::reqwest::Error,
    backoff: &mut ExponentialBackoff,
) -> Option<Duration> {
    if can_retry_method(method) {
        if error.is_timeout()
            || error.is_connect()
            || error.is_request()
            || error
                .source()
                .and_then(|inner| inner.downcast_ref::<hyper::Error>())
                .is_some_and(hyper::Error::is_closed)
        {
            backoff.next()
        } else {
            None
        }
    } else {
        None
    }
}

/// Return `Some` if the error is one that makes sense to retry and `method` is one that indicates
/// it is safe to retry.
#[must_use]
pub fn duration_from_io_error(
    method: &qcs_dependencies_client::http::Method,
    error: &std::io::Error,
    backoff: &mut ExponentialBackoff,
) -> Option<Duration> {
    use std::io::ErrorKind;
    if can_retry_method(method) {
        if matches!(
            error.kind(),
            ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
        ) {
            backoff.next()
        } else {
            None
        }
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use jiff::{SignedDuration, Timestamp, fmt::rfc2822::DateTimePrinter};
    use qcs_dependencies_client::http::{HeaderMap, HeaderValue, StatusCode, header::RETRY_AFTER};

    use super::*;

    fn retry_after(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_str(value).unwrap());
        headers
    }

    fn backoff() -> ExponentialBackoff {
        ExponentialBuilder::new().with_max_times(3).build()
    }

    #[test]
    fn retry_after_seconds() {
        let duration = duration_from_response(
            StatusCode::TOO_MANY_REQUESTS,
            &retry_after("7"),
            &mut backoff(),
        );
        assert_eq!(duration, Some(Duration::from_secs(7)));
    }

    #[test]
    fn retry_after_future_http_date() {
        let date = Timestamp::now() + SignedDuration::from_secs(60);
        let value = DateTimePrinter::new()
            .timestamp_to_rfc9110_string(&date)
            .unwrap();
        let duration = duration_from_response(
            StatusCode::SERVICE_UNAVAILABLE,
            &retry_after(&value),
            &mut backoff(),
        )
        .expect("a future date should yield a duration");
        assert!(
            duration > Duration::from_secs(50) && duration <= Duration::from_secs(60),
            "{duration:?}"
        );
    }

    #[test]
    fn retry_after_rfc_2822_date_with_offset() {
        let date = Timestamp::now() + SignedDuration::from_secs(120);
        let zoned = date.to_zoned_datetime(jiff::tz::TimeZone::fixed(jiff::tz::offset(2)));
        let value = DateTimePrinter::new()
            .zoned_datetime_to_string(&zoned)
            .unwrap();
        let duration = duration_from_response(
            StatusCode::BAD_GATEWAY,
            &retry_after(&value),
            &mut backoff(),
        )
        .expect("a future date should yield a duration");
        assert!(
            duration > Duration::from_secs(110) && duration <= Duration::from_secs(120),
            "{duration:?}"
        );
    }

    #[test]
    fn retry_after_past_http_date_is_not_retried() {
        let duration = duration_from_response(
            StatusCode::TOO_MANY_REQUESTS,
            &retry_after("Wed, 21 Oct 2015 07:28:00 GMT"),
            &mut backoff(),
        );
        assert_eq!(duration, None);
    }

    #[test]
    fn invalid_retry_after_falls_back_to_backoff() {
        let duration = duration_from_response(
            StatusCode::TOO_MANY_REQUESTS,
            &retry_after("soon"),
            &mut backoff(),
        );
        assert_eq!(duration, backoff().next());
        assert!(duration.is_some());
    }

    #[test]
    fn negative_retry_after_falls_back_to_backoff() {
        let duration = duration_from_response(
            StatusCode::TOO_MANY_REQUESTS,
            &retry_after("-5"),
            &mut backoff(),
        );
        assert_eq!(duration, backoff().next());
    }

    #[test]
    fn retry_after_named_zone_is_honored() {
        let date = Timestamp::now() + SignedDuration::from_secs(3600 * 5 + 60);
        let zoned = date.to_zoned_datetime(jiff::tz::TimeZone::fixed(jiff::tz::offset(-5)));
        let value = DateTimePrinter::new()
            .zoned_datetime_to_string(&zoned)
            .unwrap()
            .replace("-0500", "EST");
        let duration = duration_from_response(
            StatusCode::SERVICE_UNAVAILABLE,
            &retry_after(&value),
            &mut backoff(),
        )
        .expect("an obsolete zone name should be parsed");
        assert!(
            duration > Duration::from_secs(3600 * 5)
                && duration <= Duration::from_secs(3600 * 5 + 60),
            "{duration:?}"
        );
    }

    #[test]
    fn non_retry_status_is_not_retried() {
        let duration =
            duration_from_response(StatusCode::BAD_REQUEST, &retry_after("7"), &mut backoff());
        assert_eq!(duration, None);
    }
}
