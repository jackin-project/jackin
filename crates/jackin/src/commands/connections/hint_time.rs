// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::{HintRange, HintTime, HintZone, Timestamp, plain};
use jiff::civil::DateTime;
use jiff::fmt::temporal::Pieces;
use jiff::tz::{AmbiguousOffset, TimeZone};

use crate::cli::HintWhen;
use crate::error::CommandError;

const FORMS: &str = "use 2026-12-19T16:00:00-08:00, or \"2026-12-19 16:00\" with --tz";

struct Zone<'z> {
    name: &'z str,
    rules: TimeZone,
}

fn invalid(text: String) -> CommandError {
    CommandError::Argument(text)
}

impl<'z> Zone<'z> {
    fn parse(name: &'z str) -> Result<(Zone<'z>, HintZone), CommandError> {
        let refused = || {
            invalid(format!(
                "unknown time zone {}; use an IANA name such as America/Los_Angeles, or UTC",
                plain(name)
            ))
        };
        let stored = HintZone::parse(name).map_err(|_| refused())?;
        if name != "UTC" && !name.contains('/') {
            return Err(refused());
        }
        let rules = TimeZone::get(name).map_err(|_| refused())?;
        Ok((Zone { name, rules }, stored))
    }

    fn instant(&self, text: &str, local: DateTime) -> Result<jiff::Timestamp, CommandError> {
        let ambiguous = self.rules.to_ambiguous_timestamp(local);
        let problem = match ambiguous.offset() {
            AmbiguousOffset::Unambiguous { .. } => None,
            AmbiguousOffset::Gap { .. } => Some("does not exist"),
            AmbiguousOffset::Fold { .. } => Some("happens twice"),
        };
        if let Some(problem) = problem {
            return Err(invalid(format!(
                "{text} {problem} in {} because the clocks change; give the time with its UTC offset",
                self.name
            )));
        }
        ambiguous
            .unambiguous()
            .map_err(|_| invalid(format!("{text} is out of range")))
    }
}

fn instant(text: &str, zone: Option<&Zone<'_>>) -> Result<Timestamp, CommandError> {
    let shown = plain(text);
    let pieces =
        Pieces::parse(text).map_err(|_| invalid(format!("cannot read time {shown}; {FORMS}")))?;
    if pieces.time_zone_annotation().is_some() {
        return Err(invalid(format!(
            "give the time zone of {shown} with --tz, not in brackets"
        )));
    }
    let Some(time) = pieces.time() else {
        return Err(invalid(format!("{shown} has no time of day; {FORMS}")));
    };
    let local = DateTime::from_parts(pieces.date(), time);
    let at = match (pieces.to_numeric_offset(), zone) {
        (Some(offset), zone) => {
            let at = offset
                .to_timestamp(local)
                .map_err(|_| invalid(format!("{shown} is out of range")))?;
            if let Some(zone) = zone
                && zone.rules.to_offset(at) != offset
            {
                return Err(invalid(format!(
                    "the offset of {shown} is not the offset of {} at that time; leave out --tz or the offset",
                    zone.name
                )));
            }
            at
        }
        (None, Some(zone)) => zone.instant(&shown, local)?,
        (None, None) => {
            return Err(invalid(format!("{shown} has no time zone; {FORMS}")));
        }
    };
    Ok(Timestamp(at.as_second()))
}

pub(super) fn parse(
    when: &HintWhen,
    tz: Option<&str>,
    now: Timestamp,
) -> Result<(HintTime, Option<HintZone>), CommandError> {
    let (zone, stored) = tz.map(Zone::parse).transpose()?.unzip();
    let read = |text: &str| instant(text, zone.as_ref());
    let time = match (&when.at, &when.by, &when.around, when.between.as_deref()) {
        (Some(at), None, None, None) => HintTime::At(read(at)?),
        (None, Some(by), None, None) => HintTime::By(read(by)?),
        (None, None, Some(around), None) => HintTime::Around(read(around)?),
        (None, None, None, Some([from, until])) => {
            let range = HintRange::new(read(from)?, read(until)?).ok_or_else(|| {
                invalid("the first time of --between must be before the second".to_owned())
            })?;
            HintTime::Between(range)
        }
        _ => {
            return Err(invalid(
                "choose one of --at, --by, --around and --between".to_owned(),
            ));
        }
    };
    if time.end() <= now {
        return Err(invalid(
            "the time has already passed; a hint needs a time in the future".to_owned(),
        ));
    }
    Ok((time, stored))
}
