//! Short retries for sign-in, service checks and explicitly selected reads.
//! Runs on network workers. Callers opt in per operation, since some services
//! also use GET for writes. The ordinary transport timeout bounds each call.
use crate::subsonic::Error;
use std::time::{Duration, Instant};

pub(crate) fn status(code: u16) -> bool {
    matches!(code, 408 | 500 | 502 | 503 | 504)
}

pub(crate) fn curl(code: i32) -> bool {
    matches!(code, 5 | 6 | 7 | 16 | 18 | 28 | 52 | 55 | 56 | 92)
}

pub(crate) fn temporary(error: &Error) -> bool {
    match error {
        Error::Dns | Error::Connect | Error::Timeout => true,
        Error::Curl { code, .. } => curl(*code),
        Error::Http(code) => status(*code),
        _ => false,
    }
}

pub(crate) fn http<T>(reply: &Result<(u16, T), Error>) -> bool {
    match reply {
        Ok((code, _)) => status(*code),
        Err(error) => temporary(error),
    }
}

pub(crate) fn run<T>(attempt: impl FnMut() -> T, transient: impl Fn(&T) -> bool) -> T {
    retry(attempt, transient, std::thread::sleep)
}

fn retry<T>(
    mut attempt: impl FnMut() -> T,
    transient: impl Fn(&T) -> bool,
    mut wait: impl FnMut(Duration),
) -> T {
    let started = Instant::now();
    let mut result = attempt();
    for delay in [Duration::from_secs(1), Duration::from_secs(3)] {
        if !transient(&result) || started.elapsed() + delay >= Duration::from_secs(25) {
            break;
        }
        wait(delay);
        result = attempt();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovers_after_dns_and_gateway_failures() {
        let mut replies = [Err(Error::Dns), Ok((503, ())), Ok((200, ()))].into_iter();
        let mut delays = Vec::new();
        let result = retry(
            || replies.next().unwrap(),
            http,
            |d| delays.push(d.as_secs()),
        );
        assert_eq!(result, Ok((200, ())));
        assert_eq!(delays, [1, 3]);
    }

    #[test]
    fn stops_after_three_attempts_or_a_definitive_answer() {
        for code in [401, 403, 404, 429, 500, 502, 504] {
            let mut calls = 0;
            let result = retry(
                || {
                    calls += 1;
                    Ok((code, ()))
                },
                http,
                |_| {},
            );
            assert_eq!(result, Ok((code, ())));
            assert_eq!(calls, if code >= 500 { 3 } else { 1 });
        }
        for error in [
            Error::Tls,
            Error::WrongCredentials,
            Error::InvalidUrl,
            Error::TooLarge,
        ] {
            assert!(!temporary(&error));
        }
    }
}
