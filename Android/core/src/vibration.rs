//! Makes out how the device vibrates from what its vibrator service writes for `dumpsys vibrator_manager`, the only place
//! that says: the vibration that runs, in full, and the last ones, a line each. The two write an effect in ways of their
//! own, `Step{amplitude=0.5, duration=80}` and `Step=80ms(amplitude=0.50)`, and Android 14 writes everything in one line.

use std::time::{Duration, Instant};

use pinnace_protocol::codec::{VibrationPattern, VibrationStep};

/// The most steps a pattern has on the wire.
const MAX_STEPS: usize = 256;
/// The longest vibration still worth playing once it is over on the device.
const LATE: Duration = Duration::from_millis(500);
/// How much of a pattern may be left when the device's own is over without the client being told.
const TAIL: Duration = Duration::from_millis(100);
/// How long the motor runs before it counts as one of the vibrations the service doesn't describe, such as those a game's
/// sound carries.
const UNDESCRIBED_AFTER: Duration = Duration::from_millis(100);
/// How long the plain vibration in place of an undescribed one lasts at most.
const PLAIN_MS: u32 = 30_000;

/// What the operating phone was last told to do, to tell it only what is new.
#[derive(Default)]
pub struct Player {
    /// The last vibration that was dealt with, by when the service got it, as it writes that: `12-27 15:06:18.868`.
    last: Option<String>,
    playing: Option<Playing>,
    /// Since when the motor runs without the service saying what for.
    undescribed_since: Option<Instant>,
}

struct Playing {
    /// `None` for one that repeats.
    ends: Option<Instant>,
    /// Whether it stands for a vibration the service doesn't describe, which lasts as long as the motor runs.
    plain: bool,
}

impl Player {
    pub fn is_playing(&self) -> bool {
        self.playing.is_some()
    }

    /// What to tell the phone given the service's `dump` and whether the motor runs: a pattern to play, `Some(None)` to
    /// stop, or `None` for nothing new. What was over before the first look isn't played.
    pub fn look(&mut self, dump: &str, on: bool, now: Instant) -> Option<Option<VibrationPattern>> {
        let first = self.last.is_none();
        let last = self.last.get_or_insert_default();
        if let Some((id, effect)) = running(dump) {
            if last == id {
                return None;
            }
            if let Some(pattern) = pattern(effect) {
                *last = id.to_owned();
                self.undescribed_since = None;
                self.playing = Some(Playing { ends: length(&pattern).map(|length| now + length), plain: false });
                return Some(Some(pattern));
            }
        }
        // A tap is over before the dump is read.
        let newest = finished(dump).max_by_key(|(id, _)| *id).filter(|(id, _)| *id > last.as_str());
        if let Some((id, effect)) = newest {
            *last = id.to_owned();
            let late = pattern(effect).filter(|pattern| length(pattern).is_some_and(|length| length <= LATE));
            if !first && late.is_some() {
                // The device is through with it, so it plays to its end.
                self.playing = None;
                return Some(late);
            }
        }
        if on && self.playing.as_ref().is_some_and(|playing| playing.plain) {
            return None;
        }
        if self.playing.take().is_some_and(|playing| playing.ends.is_none_or(|ends| ends > now + TAIL)) {
            return Some(None);
        }
        if !on {
            self.undescribed_since = None;
            return None;
        }
        if now - *self.undescribed_since.get_or_insert(now) < UNDESCRIBED_AFTER {
            return None;
        }
        self.playing = Some(Playing { ends: Some(now + Duration::from_millis(PLAIN_MS.into())), plain: true });
        let steps = vec![VibrationStep::Buzz { milliseconds: PLAIN_MS, from: 0.5, to: 0.5, sharpness: 0.5 }];
        Some(Some(VibrationPattern { steps, repeat_from: None }))
    }
}

/// The id and the effect of the vibration that runs.
fn running(dump: &str) -> Option<(&str, &str)> {
    let section = field(dump, "CurrentVibration:", "NextVibration:")?;
    if section.contains("status = running") {
        return Some((field(section, "createTime = ", "\n")?, field(section, "playedEffect = ", "\n")?));
    }
    section.contains("status: running").then(|| in_one_line(section))?
}

/// The ids and the effects of the last vibrations that ran.
fn finished(dump: &str) -> impl Iterator<Item = (&str, &str)> {
    dump.lines().filter_map(|line| {
        if line.contains("createTime: ") {
            let ran = line.contains("status: finished") || line.contains("status: cancelled");
            return ran.then(|| in_one_line(line))?;
        }
        let mut columns = line.split(" | ").map(str::trim);
        let (id, kind, status) = (columns.next()?, columns.next()?, columns.next()?);
        let ran = kind == "effect" && (status == "finished" || status.starts_with("cancelled"));
        ran.then_some((id, field(line, "played: ", " | original:")?))
    })
}

/// A vibration as Android 14 writes it.
fn in_one_line(line: &str) -> Option<(&str, &str)> {
    Some((field(line, "createTime: ", ",")?, field(line, " effect: ", ", originalEffect:")?))
}

/// What `text` says between `name` and `end`, or its own end.
fn field<'a>(text: &'a str, name: &str, end: &str) -> Option<&'a str> {
    let value = &text[text.find(name)? + name.len()..];
    Some(&value[..value.find(end).unwrap_or(value.len())])
}

/// `effect` as a pattern, `None` when nothing in it can be made out.
fn pattern(effect: &str) -> Option<VibrationPattern> {
    // One motor stands for them all, and the first of several effects in a row for the rest.
    let end = ["Composed{", "vibrator(id=", "delayMs="]
        .iter()
        .filter_map(|mark| Some(effect.match_indices(mark).nth(1)?.0))
        .min()
        .unwrap_or(effect.len());
    let effect = &effect[..end];
    let mut steps = Vec::new();
    // The step each segment begins at, as the effect repeats from a segment.
    let mut begins = Vec::new();
    for segment in effect.split(['}', ')']) {
        let Some((head, body)) = segment.rfind(['{', '(']).map(|open| (&segment[..open], &segment[open + 1..])) else {
            continue;
        };
        let head = &head[head.rfind(['[', '{', ',', ' ']).map_or(0, |before| before + 1)..];
        // `Step{…}` has everything within; `Step=80ms(…)` and `Primitive=CLICK(…)` have the length or the kind before.
        let (name, kind) = head.split_once('=').unwrap_or((head, ""));
        let begin = steps.len();
        match name {
            "Step" | "Ramp" | "Pwle" | "BasicPwle" => stretch(kind, body, &mut steps),
            "Primitive" => primitive(kind, body, &mut steps),
            "Prebaked" => prebaked(kind, body, &mut steps),
            _ => continue,
        }
        begins.push(begin);
    }
    if steps.is_empty() {
        return None;
    }
    let whole = steps.len() <= MAX_STEPS;
    steps.truncate(MAX_STEPS);
    let repeat_from = value(effect, "repeat=")
        .filter(|segment| whole && *segment >= 0.0)
        .and_then(|segment| begins.get(segment as usize).copied())
        // A part that takes no time can't be repeated.
        .filter(|begin| steps[*begin..].iter().any(|step| !step_length(step).is_zero()));
    Some(VibrationPattern { steps, repeat_from: repeat_from.map(|begin| begin as u32) })
}

/// A stretch of time at one amplitude, or going from one to another.
fn stretch(kind: &str, body: &str, steps: &mut Vec<VibrationStep>) {
    let either = |names: &[&str]| names.iter().find_map(|name| value(body, name));
    let milliseconds = value(body, "duration=").or_else(|| number(kind)).unwrap_or(0.0) as u32;
    let from = intensity(either(&["startAmplitude=", "startIntensity=", "amplitude=", "intensity="]).unwrap_or(-1.0));
    let to = either(&["endAmplitude=", "endIntensity=", " to "]).map_or(from, intensity);
    if from == 0.0 && to == 0.0 {
        return pause(milliseconds, steps);
    }
    if milliseconds == 0 {
        return;
    }
    let sharpness = value(body, "startSharpness=").or_else(|| {
        // After an `@` comes a frequency, or already the sharpness. 0 is for the motor's own frequency.
        let at = either(&["startFrequencyHz=", "frequencyHz=", "@ "]).filter(|at| *at > 0.0)?;
        // Motors go from about 80 to 230 Hz, dull to crisp.
        Some(if body.contains("Hz") { (at - 80.0) / 150.0 } else { at })
    });
    steps.push(VibrationStep::Buzz {
        milliseconds,
        from: from.into(),
        to: to.into(),
        sharpness: sharpness.unwrap_or(0.5).clamp(0.0, 1.0).into(),
    });
}

/// One of the short shapes apps put together, each made for the motor by its maker.
fn primitive(kind: &str, body: &str, steps: &mut Vec<VibrationStep>) {
    let kind = if kind.is_empty() { field(body, "primitive=", ",").unwrap_or_default() } else { kind };
    let before = ["delay=", "pause=", "startOffset="].iter().find_map(|name| value(body, name));
    pause(before.unwrap_or(0.0) as u32, steps);
    shape(kind, intensity(value(body, "scale=").unwrap_or(1.0)), steps);
}

/// One of the effects the system names.
fn prebaked(kind: &str, body: &str, steps: &mut Vec<VibrationStep>) {
    let (kind, strength) = if kind.is_empty() {
        (field(body, "effect=", ",").unwrap_or_default(), field(body, "strength=", ",").unwrap_or_default())
    } else {
        (kind, body.split(',').next().unwrap_or_default())
    };
    let scale = match strength {
        "LIGHT" => 0.5,
        "STRONG" => 1.0,
        _ => 0.75,
    };
    shape(kind, scale, steps);
}

/// What the shape `kind` feels like, for as long as a motor takes for it.
fn shape(kind: &str, scale: f32, steps: &mut Vec<VibrationStep>) {
    if scale == 0.0 {
        return;
    }
    let tap = |strength: f32, sharpness: f32| VibrationStep::Tap {
        intensity: (scale * strength).min(1.0).into(),
        sharpness: sharpness.into(),
    };
    let buzz = |milliseconds, from: f32, to: f32| VibrationStep::Buzz {
        milliseconds,
        from: (scale * from).into(),
        to: (scale * to).into(),
        sharpness: 0.3,
    };
    let rest = |milliseconds| VibrationStep::Pause { milliseconds };
    match kind {
        "CLICK" | "POP" => steps.extend([tap(1.0, 0.8), rest(20)]),
        "HEAVY_CLICK" => steps.extend([tap(1.3, 0.5), rest(30)]),
        "DOUBLE_CLICK" => steps.extend([tap(1.0, 0.8), rest(120), tap(1.0, 0.8), rest(20)]),
        "TICK" | "TEXTURE_TICK" => steps.extend([tap(0.6, 1.0), rest(10)]),
        "LOW_TICK" => steps.extend([tap(0.5, 0.2), rest(12)]),
        "THUD" => steps.extend([tap(1.0, 0.1), buzz(150, 0.6, 0.0)]),
        "SPIN" => steps.extend([buzz(65, 0.0, 1.0), buzz(65, 1.0, 0.0)]),
        "QUICK_RISE" => steps.push(buzz(150, 0.0, 1.0)),
        "SLOW_RISE" => steps.push(buzz(500, 0.0, 1.0)),
        "QUICK_FALL" => steps.push(buzz(100, 1.0, 0.0)),
        _ => {}
    }
}

fn pause(milliseconds: u32, steps: &mut Vec<VibrationStep>) {
    if milliseconds > 0 {
        steps.push(VibrationStep::Pause { milliseconds });
    }
}

/// An amplitude or a scale as an intensity: below 0 is for the device's default.
fn intensity(value: f32) -> f32 {
    if value < 0.0 { 0.5 } else { value.min(1.0) }
}

fn value(text: &str, name: &str) -> Option<f32> {
    number(&text[text.find(name)? + name.len()..])
}

/// The number `text` begins with.
fn number(text: &str) -> Option<f32> {
    let end = text.find(|next: char| !matches!(next, '0'..='9' | '.' | '-' | 'E')).unwrap_or(text.len());
    text[..end].parse().ok()
}

/// How long `pattern` takes, `None` when it repeats.
fn length(pattern: &VibrationPattern) -> Option<Duration> {
    pattern.repeat_from.is_none().then(|| pattern.steps.iter().map(step_length).sum())
}

fn step_length(step: &VibrationStep) -> Duration {
    match step {
        VibrationStep::Tap { .. } => Duration::ZERO,
        VibrationStep::Buzz { milliseconds, .. } | VibrationStep::Pause { milliseconds } => {
            Duration::from_millis((*milliseconds).into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use VibrationStep::{Buzz, Pause, Tap};

    fn dump(running: Option<(&str, &str)>, finished: &[(&str, &str, &str)]) -> String {
        let running = running.map_or("    null\n".to_owned(), |(id, effect)| {
            format!(
                "    Vibration:\n      status = running\n      durationMs = -1\n      createTime = {id}\n      \
                 startTime = {id}\n      endTime = null\n      playedEffect = {effect}\n      originalEffect = null\n"
            )
        });
        let finished: String = (finished.iter())
            .map(|(id, status, effect)| {
                format!(
                    "      {id} |   effect | {status:>20} | duration:    95ms | start: 15:06:18.869 | end: 15:06:18.964 | \
                     scale:      NONE (1.00) | usage: TOUCH | app (uid=1, deviceId=0) | reason: null | \
                     played: {effect} | original: null\n"
                )
            })
            .collect();
        format!("VibratorManagerService:\n  CurrentVibration:\n{running}  \n  NextVibration:\n    null\n  \n  Recent vibrations:\n    TOUCH:\n{finished}\n")
    }

    fn steps(effect: &str) -> Vec<VibrationStep> {
        pattern(effect).unwrap().steps
    }

    fn buzz(milliseconds: u32, from: f32, to: f32, sharpness: f32) -> VibrationStep {
        Buzz { milliseconds, from: from.into(), to: to.into(), sharpness: sharpness.into() }
    }

    fn tap(intensity: f32, sharpness: f32) -> VibrationStep {
        Tap { intensity: intensity.into(), sharpness: sharpness.into() }
    }

    #[test]
    fn both_ways_of_writing_a_waveform_read_the_same() {
        let expected = [buzz(80, 0.25, 0.25, 0.5), Pause { milliseconds: 60 }, buzz(900, 0.75, 0.75, 0.5)];
        let whole = "Mono{mEffect=Composed{segments=[Step{amplitude=0.25, duration=80}, Step{amplitude=0.0, duration=60}, \
                     Step{amplitude=0.75, frequencyHz=0.0, duration=900}], repeat=1}}";
        assert_eq!(steps(whole), expected);
        assert_eq!(pattern(whole).unwrap().repeat_from, Some(1));
        let short = "[Step=80ms(amplitude=0.25, startTime=-1),Step=60ms(amplitude=0.00, startTime=-1),\
                     Step=900ms(amplitude=0.75)], repeat=1";
        assert_eq!(pattern(short), pattern(whole));
    }

    #[test]
    fn sweeps_keep_their_ends_and_take_their_sharpness_from_the_frequency() {
        let sweep = [buzz(300, 0.0, 0.5, 0.5), buzz(200, 0.5, 0.0, 1.0)];
        assert_eq!(
            steps(
                "Stereo{mEffects={1=Composed{segments=[Pwle{startAmplitude=0.0, endAmplitude=0.5, startFrequencyHz=155.0, \
                 endFrequencyHz=155.0, duration=300}, Pwle{startAmplitude=0.5, endAmplitude=0.0, startFrequencyHz=230.0, \
                 endFrequencyHz=155.0, duration=200}], repeat=-1}, 2=Composed{segments=[Step{amplitude=1.0, duration=9}], \
                 repeat=-1}}}"
            ),
            sweep
        );
        assert_eq!(
            steps(
                "Stereo{vibrator(id=0): [Pwle=300ms(amplitude=0.00 @ 155.00Hz to 0.50 @ 155.00Hz, startTime=-1),\
                 Pwle=200ms(amplitude=0.50 @ 230.00Hz to 0.00 @ 155.00Hz, startTime=-1)]}"
            ),
            sweep
        );
        assert_eq!(steps("BasicPwle=200ms(intensity=0.50 @ 0.25 to 1.00 @ 0.75)"), [buzz(200, 0.5, 1.0, 0.25)]);
        assert_eq!(steps("Step{amplitude=1.0E-4, duration=5}"), [buzz(5, 1.0E-4, 1.0E-4, 0.5)]);
    }

    #[test]
    fn shapes_become_taps_with_the_pauses_between_them() {
        let two = [
            tap(1.0, 0.8),
            Pause { milliseconds: 20 },
            Pause { milliseconds: 50 },
            tap(0.6, 1.0),
            Pause { milliseconds: 10 },
        ];
        assert_eq!(
            steps(
                "Mono{mEffect=Composed{segments=[Primitive{primitive=CLICK, scale=1.0, delay=0, delayType=PAUSE}, \
                 Primitive{primitive=TICK, scale=1.0, delay=50, delayType=PAUSE}], repeat=-1}}"
            ),
            two
        );
        assert_eq!(steps("[Primitive=CLICK(scale=1.00, pause=0ms),Primitive=TICK(scale=1.00, delay=50ms)]"), two);
        let click = [tap(0.5, 0.8), Pause { milliseconds: 20 }];
        assert_eq!(steps("Mono{mEffect=Composed{segments=[Prebaked{effect=CLICK, strength=LIGHT, fallback=false}], repeat=-1}}"), click);
        assert_eq!(steps("Prebaked=CLICK(LIGHT, with fallback, startTime=-1)"), click);
    }

    #[test]
    fn what_can_not_be_made_out_is_no_pattern() {
        for effect in ["null", "VendorEffect{vendorData=PersistableBundle[{}], strength=MEDIUM}", "Prebaked=21(STRONG, no fallback)"] {
            assert_eq!(pattern(effect), None, "{effect}");
        }
        let long = vec!["Step=10ms(amplitude=1.00)"; 300].join(",");
        let cut = pattern(&format!("[{long}], repeat=0")).unwrap();
        assert_eq!((cut.steps.len(), cut.repeat_from), (MAX_STEPS, None));
    }

    #[test]
    fn a_repeating_vibration_plays_once_and_stops_with_the_device() {
        let (mut player, now) = (Player::default(), Instant::now());
        let ringing = dump(
            Some(("12-27 15:00:02.000", "Mono{mEffect=Composed{segments=[Step{amplitude=0.5, duration=300}, Step{amplitude=0.0, duration=300}], repeat=0}}")),
            &[("12-27 15:00:01.000", "finished", "Primitive=CLICK(scale=0.50, pause=0ms)")],
        );
        let pattern = player.look(&ringing, true, now).unwrap().unwrap();
        assert_eq!(pattern.repeat_from, Some(0));
        // In a pause of its own.
        assert_eq!(player.look(&ringing, false, now + Duration::from_secs(2)), None);
        assert!(player.is_playing());
        let over = dump(None, &[("12-27 15:00:02.000", "cancelled_by_user", "[Step=300ms(amplitude=0.50),Step=300ms(amplitude=0.00)], repeat=0")]);
        assert_eq!(player.look(&over, false, now + Duration::from_secs(9)), Some(None));
        assert_eq!(player.look(&over, false, now + Duration::from_secs(10)), None);
        assert!(!player.is_playing());
    }

    #[test]
    fn a_tap_that_is_over_already_plays_late_and_only_once() {
        let (mut player, now) = (Player::default(), Instant::now());
        let before = ("12-27 15:00:01.000", "finished", "Primitive=CLICK(scale=0.50, pause=0ms)");
        assert_eq!(player.look(&dump(None, &[before]), false, now), None);
        let ignored = ("12-27 15:00:03.000", "ignored_for_settings", "Primitive=THUD(scale=1.00, pause=0ms)");
        let tapped = dump(None, &[("12-27 15:00:02.000", "finished", "Primitive=TICK(scale=1.00, pause=0ms)"), before, ignored]);
        let tick = player.look(&tapped, true, now).unwrap().unwrap();
        assert_eq!(tick.steps, [tap(0.6, 1.0), Pause { milliseconds: 10 }]);
        assert_eq!(player.look(&tapped, false, now), None);
        let long = dump(None, &[("12-27 15:00:04.000", "cancelled_superseded", "Step=9000ms(amplitude=1.00)")]);
        assert_eq!(player.look(&long, false, now), None);
    }

    #[test]
    fn the_first_vibration_of_a_device_plays() {
        let (mut player, now) = (Player::default(), Instant::now());
        assert_eq!(player.look(&dump(None, &[]), false, now), None);
        let tapped = dump(None, &[("12-27 15:00:02.000", "finished", "Primitive=TICK(scale=1.00, pause=0ms)")]);
        assert!(matches!(player.look(&tapped, false, now), Some(Some(_))));
    }

    #[test]
    fn a_vibration_nothing_describes_is_a_plain_one_for_as_long_as_the_motor_runs() {
        let (mut player, now) = (Player::default(), Instant::now());
        let nothing = dump(None, &[]);
        assert_eq!(player.look(&nothing, true, now), None);
        let later = now + Duration::from_millis(250);
        let plain = player.look(&nothing, true, later).unwrap().unwrap();
        assert_eq!(plain, VibrationPattern { steps: vec![buzz(PLAIN_MS, 0.5, 0.5, 0.5)], repeat_from: None });
        assert_eq!(player.look(&nothing, true, later + Duration::from_secs(60)), None);
        assert_eq!(player.look(&nothing, false, later + Duration::from_secs(1)), Some(None));
        assert_eq!(player.look(&nothing, false, later + Duration::from_secs(2)), None);
    }

    #[test]
    fn android_14_writes_it_in_one_line() {
        let vibration = |id: &str, status: &str| {
            format!(
                "    createTime: {id}, startTime: {id}, endTime: null, durationMs: 0, status: {status}, effect: \
                 Mono{{mEffect=Composed{{segments=[Step{{amplitude=0.5, frequencyHz=0.0, duration=40}}], repeat=-1}}}}, \
                 originalEffect: null, scale: 1.0, callerInfo: null\n"
            )
        };
        let dump = |running: &str, last: &str| {
            format!("Vibrator Manager Service:\n  mCurrentVibration:\n{running}\n  mNextVibration:\n    null\n\n  Previous vibrations for usage TOUCH:\n{last}")
        };
        let (mut player, now) = (Player::default(), Instant::now());
        let expected = Some(Some(VibrationPattern { steps: vec![buzz(40, 0.5, 0.5, 0.5)], repeat_from: None }));
        assert_eq!(player.look(&dump("    null\n", &vibration("12-27 15:00:01.000", "finished")), false, now), None);
        assert_eq!(player.look(&dump(&vibration("12-27 15:00:02.000", "running"), ""), true, now), expected);
        assert_eq!(player.look(&dump("    null\n", &vibration("12-27 15:00:03.000", "finished")), false, now), expected);
    }
}
