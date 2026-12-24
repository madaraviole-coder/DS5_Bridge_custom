#[derive(Clone, Copy)]
pub struct HapticsConfig {
    gain: f32,
    filter: f32,
    attack: f32,
    release: f32,
    focus_gain: f32,
    response_gain: f32,
    punch: f32,
}

impl HapticsConfig {
    pub fn new(gain: i32, focus: &str, response: &str, attack: &str, release: &str) -> Self {
        let (filter, focus_gain) = match focus.to_ascii_lowercase().as_str() {
            "deep" => (0.01039, 1.35),
            "punchy" => (0.03095, 1.12),
            "wide" => (0.05123, 0.92),
            _ => (0.02074, 1.0),
        };
        let (response_gain, punch) = match response.to_ascii_lowercase().as_str() {
            "subtle" => (0.68, 0.0),
            "strong" => (1.0, 3.0),
            _ => (1.0, 1.5),
        };
        let attack = match attack.to_ascii_lowercase().as_str() {
            "soft" => 0.20,
            "fast" => 0.65,
            "sharp" => 0.90,
            _ => 0.40,
        };
        let release = match release.to_ascii_lowercase().as_str() {
            "tight" => 0.055,
            "smooth" => 0.012,
            "long" => 0.006,
            _ => 0.025,
        };
        Self {
            gain: gain.clamp(0, 200) as f32 / 100.0,
            filter,
            attack,
            release,
            focus_gain,
            response_gain,
            punch,
        }
    }

    pub fn control_line(line: &str) -> Option<Self> {
        let mut words = line.split_whitespace();
        if !words.next()?.eq_ignore_ascii_case("haptics-config") {
            return None;
        }
        let gain = words.next()?.parse().ok()?;
        Some(Self::new(
            gain,
            words.next()?,
            words.next()?,
            words.next().unwrap_or("balanced"),
            words.next().unwrap_or("balanced"),
        ))
    }
}

#[derive(Default)]
struct Motor {
    filtered: f32,
    envelope: f32,
}

impl Motor {
    fn follow(&mut self, sample: f32, config: HapticsConfig) {
        self.filtered += (sample - self.filtered) * config.filter;
        let target = self.filtered.abs();
        let rate = if target > self.envelope {
            config.attack
        } else {
            config.release
        };
        self.envelope += (target - self.envelope) * rate;
    }

    fn output(&self, gain: f32, punch: f32) -> f32 {
        let envelope_gain = 1.0 + punch * self.envelope.clamp(0.0, 1.0);
        let sample = (self.filtered * gain * envelope_gain).clamp(-4.0, 4.0);
        let squared = sample * sample;
        ((sample * (27.0 + squared)) / (27.0 + 9.0 * squared)).clamp(-1.0, 1.0)
    }
}

pub struct HapticsDsp {
    config: HapticsConfig,
    motors: [Motor; 2],
    gate: f32,
    ramp: f32,
}

impl HapticsDsp {
    pub fn new(config: HapticsConfig) -> Self {
        Self {
            config,
            motors: Default::default(),
            gate: 0.0,
            ramp: 0.0,
        }
    }

    pub fn process(&mut self, samples: [f32; 2]) -> [f32; 2] {
        for (motor, sample) in self.motors.iter_mut().zip(samples) {
            motor.follow(sample, self.config);
        }
        let threshold = self.motors[0].envelope.max(self.motors[1].envelope);
        let target = if threshold > 0.003 { 1.0 } else { 0.0 };
        let rate = if target > self.gate { 0.035 } else { 0.004 };
        self.gate += (target - self.gate) * rate;
        self.ramp = (self.ramp + 0.004).min(1.0);
        let gain = self.config.gain
            * self.config.focus_gain
            * self.gate
            * self.ramp
            * self.config.response_gain;
        [
            self.motors[0].output(gain, self.config.punch),
            self.motors[1].output(gain, self.config.punch),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_stereo_gain_and_control_reset() {
        let config =
            HapticsConfig::control_line("haptics-config 125 deep strong fast smooth").unwrap();
        let mut dsp = HapticsDsp::new(config);
        assert_eq!(dsp.process([0.0; 2]), [0.0; 2]);
        let output = (0..1024).fold([0.0; 2], |_, _| dsp.process([0.25, -0.5]));
        assert!((output[0] - 0.637_37).abs() < 0.0002, "{output:?}");
        assert!((output[1] + 0.989_46).abs() < 0.0002, "{output:?}");
        let mute = HapticsConfig::control_line("haptics-config 0 wide subtle").unwrap();
        assert_eq!(HapticsDsp::new(mute).process([1.0, -1.0]), [0.0; 2]);
    }
}
