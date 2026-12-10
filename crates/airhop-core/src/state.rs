use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PauseReason {
    /// Link of the selected source adapter went down (e.g. VPN disconnected).
    SourceLinkDown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HotspotState {
    Stopped,
    Starting,
    Running,
    /// AP stays up, client traffic is blocked. No fallback to another adapter.
    Paused(PauseReason),
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Start,
    Started,
    StartFailed,
    SourceDown,
    SourceUp,
    Stop,
}

impl HotspotState {
    /// Pure transition function so the pause/resume policy is unit-testable.
    pub fn next(self, ev: Event) -> HotspotState {
        use Event::*;
        use HotspotState::*;
        match (self, ev) {
            (Stopped | Failed, Start) => Starting,
            (Starting, Started) => Running,
            (Starting, StartFailed) => Failed,
            (Starting, SourceDown) => Paused(PauseReason::SourceLinkDown),
            (Running, SourceDown) => Paused(PauseReason::SourceLinkDown),
            (Paused(_), SourceUp) => Running,
            (_, Stop) => Stopped,
            (s, _) => s,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_and_resumes_with_source() {
        let s = HotspotState::Stopped
            .next(Event::Start)
            .next(Event::Started)
            .next(Event::SourceDown);
        assert_eq!(s, HotspotState::Paused(PauseReason::SourceLinkDown));
        assert_eq!(s.next(Event::SourceUp), HotspotState::Running);
    }

    #[test]
    fn stop_always_stops() {
        let s = HotspotState::Paused(PauseReason::SourceLinkDown);
        assert_eq!(s.next(Event::Stop), HotspotState::Stopped);
    }
}
