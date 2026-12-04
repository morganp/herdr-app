//! The connection state of one machine, as a pure transition function.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// No connection and none being made: before the first start, after a lost link, after a stop.
    Disconnected,
    /// The ssh child is starting and SFTP is being negotiated. `attempt` counts from 1.
    Connecting { attempt: u32 },
    Connected,
    /// The last attempt failed; another follows after the backoff.
    Failed { attempt: u32, error: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// First start.
    Start,
    /// The backoff elapsed: try again.
    Retry,
    ConnectOk,
    ConnectErr(String),
    /// The link of a connected session broke (child exit, request timeout, keepalive).
    LinkLost,
    Stop,
}

impl State {
    pub fn name(&self) -> &'static str {
        match self {
            State::Disconnected => "disconnected",
            State::Connecting { .. } => "connecting",
            State::Connected => "connected",
            State::Failed { .. } => "failed",
        }
    }

    /// The state after `event`. An event that does not apply changes nothing.
    pub fn next(&self, event: &Event) -> State {
        match (self, event) {
            (_, Event::Stop) => State::Disconnected,
            (State::Disconnected, Event::Start | Event::Retry) => State::Connecting { attempt: 1 },
            (State::Failed { attempt, .. }, Event::Retry) => State::Connecting { attempt: attempt + 1 },
            (State::Connecting { .. }, Event::ConnectOk) => State::Connected,
            (State::Connecting { attempt }, Event::ConnectErr(error)) => State::Failed { attempt: *attempt, error: error.clone() },
            (State::Connected, Event::LinkLost) => State::Disconnected,
            (state, _) => state.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(events: &[Event]) -> State {
        events.iter().fold(State::Disconnected, |state, event| state.next(event))
    }

    #[test]
    fn connects_then_survives_a_lost_link() {
        assert_eq!(run(&[Event::Start]), State::Connecting { attempt: 1 });
        assert_eq!(run(&[Event::Start, Event::ConnectOk]), State::Connected);
        assert_eq!(run(&[Event::Start, Event::ConnectOk, Event::LinkLost]), State::Disconnected);
        assert_eq!(run(&[Event::Start, Event::ConnectOk, Event::LinkLost, Event::Retry, Event::ConnectOk]), State::Connected);
    }

    #[test]
    fn failures_count_attempts() {
        let state = run(&[Event::Start, Event::ConnectErr("no route".into()), Event::Retry, Event::ConnectErr("no route".into()), Event::Retry]);
        assert_eq!(state, State::Connecting { attempt: 3 });
        assert_eq!(run(&[Event::Start, Event::ConnectErr("x".into())]), State::Failed { attempt: 1, error: "x".into() });
    }

    #[test]
    fn stop_always_disconnects_and_odd_events_do_nothing() {
        for events in [vec![Event::Start], vec![Event::Start, Event::ConnectOk], vec![Event::Start, Event::ConnectErr("x".into())]] {
            let mut all = events.clone();
            all.push(Event::Stop);
            assert_eq!(run(&all), State::Disconnected);
        }
        assert_eq!(run(&[Event::LinkLost, Event::ConnectOk]), State::Disconnected);
        assert_eq!(run(&[Event::Start, Event::Start]), State::Connecting { attempt: 1 });
        assert_eq!(State::Connected.next(&Event::Retry), State::Connected);
    }

    #[test]
    fn names_are_stable() {
        assert_eq!(State::Disconnected.name(), "disconnected");
        assert_eq!(State::Connecting { attempt: 2 }.name(), "connecting");
        assert_eq!(State::Connected.name(), "connected");
        assert_eq!(State::Failed { attempt: 1, error: String::new() }.name(), "failed");
    }
}
