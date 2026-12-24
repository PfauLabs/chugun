#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    SwitchOff,
    Killed,
    Unavailable,
    LaterAttempt,
    InputsMoved,
    FailureUnconfirmed,
    Flaky,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fence {
    Held,
    Killed,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Confirm {
    Settled,
    Unconfirmed,
    Flaky,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Facts {
    pub switch_on: bool,
    pub fence: Fence,
    pub attempt: u32,
    pub inputs_moved: bool,
    pub confirm: Confirm,
}

impl Facts {
    #[must_use]
    pub fn clean() -> Self {
        Self {
            switch_on: true,
            fence: Fence::Held,
            attempt: 1,
            inputs_moved: false,
            confirm: Confirm::Settled,
        }
    }
}

/// The only place that decides a publish. A fence kill, a missing fence, a later attempt, a
/// moved input, an unconfirmed failure and a flaky test each give no record.
///
/// # Errors
/// Returns the first reason that forbids the publish.
pub(crate) fn may_publish(f: Facts) -> Result<(), Refusal> {
    let checks = [
        (!f.switch_on, Refusal::SwitchOff),
        (f.fence == Fence::Killed, Refusal::Killed),
        (f.fence == Fence::Unavailable, Refusal::Unavailable),
        (f.attempt != 1, Refusal::LaterAttempt),
        (f.inputs_moved, Refusal::InputsMoved),
        (
            f.confirm == Confirm::Unconfirmed,
            Refusal::FailureUnconfirmed,
        ),
        (f.confirm == Confirm::Flaky, Refusal::Flaky),
    ];
    checks
        .into_iter()
        .find_map(|(bad, reason)| bad.then_some(reason))
        .map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::{Confirm, Facts, Fence, may_publish};

    #[test]
    fn each_fact_alone_stops_the_publish_and_a_clean_run_publishes() {
        assert_eq!(may_publish(Facts::clean()), Ok(()));
        let stops = [
            Facts {
                switch_on: false,
                ..Facts::clean()
            },
            Facts {
                fence: Fence::Killed,
                ..Facts::clean()
            },
            Facts {
                fence: Fence::Unavailable,
                ..Facts::clean()
            },
            Facts {
                attempt: 2,
                ..Facts::clean()
            },
            Facts {
                inputs_moved: true,
                ..Facts::clean()
            },
            Facts {
                confirm: Confirm::Unconfirmed,
                ..Facts::clean()
            },
            Facts {
                confirm: Confirm::Flaky,
                ..Facts::clean()
            },
        ];
        for f in stops {
            assert!(may_publish(f).is_err(), "{f:?}");
        }
    }
}
