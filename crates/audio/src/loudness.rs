const SUB_BLOCK_FRAMES: usize = 4_800;
const SUB_BLOCKS_PER_BLOCK: usize = 4;
const ABSOLUTE_GATE_LUFS: f64 = -70.0;
const RELATIVE_GATE_LU: f64 = -10.0;

pub const AUTO_GAIN_TARGET_LUFS: f32 = -16.0;
pub const AUTO_GAIN_PEAK_CEILING_DBFS: f32 = -1.0;
pub const AUTO_GAIN_MIN_DB: f32 = -12.0;
pub const AUTO_GAIN_MAX_DB: f32 = 15.0;
const AUTO_GAIN_DEAD_ZONE_DB: f32 = 0.5;
const AUTO_GAIN_MIN_INPUT_LUFS: f32 = -60.0;

#[derive(Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 3],
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

impl Biquad {
    const fn new(b: [f64; 3], a: [f64; 3]) -> Self {
        Self {
            b,
            a,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    fn process(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.b[1] * self.x1 + self.b[2] * self.x2
            - self.a[1] * self.y1
            - self.a[2] * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

// K-weighting coefficients for 48 kHz from ITU-R BS.1770-4, tables 1 and 2.
const SHELF: Biquad = Biquad::new(
    [1.53512485958697, -2.69169618940638, 1.19839281085285],
    [1.0, -1.69065929318241, 0.73248077421585],
);
const HIGH_PASS: Biquad = Biquad::new([1.0, -2.0, 1.0], [1.0, -1.99004745483398, 0.99007225036621]);

#[derive(Clone, Copy)]
struct Channel {
    shelf: Biquad,
    high_pass: Biquad,
    sum_squares: f64,
}

pub struct LoudnessMeter {
    channels: Vec<Channel>,
    next_channel: usize,
    sub_block_frames: usize,
    recent_sub_blocks: [f64; SUB_BLOCKS_PER_BLOCK],
    sub_blocks_seen: usize,
    block_powers: Vec<f64>,
    peak: f32,
}

impl LoudnessMeter {
    pub fn new(channels: usize) -> Self {
        let channel = Channel {
            shelf: SHELF,
            high_pass: HIGH_PASS,
            sum_squares: 0.0,
        };
        Self {
            channels: vec![channel; channels.max(1)],
            next_channel: 0,
            sub_block_frames: 0,
            recent_sub_blocks: [0.0; SUB_BLOCKS_PER_BLOCK],
            sub_blocks_seen: 0,
            block_powers: Vec::new(),
            peak: 0.0,
        }
    }

    pub fn push_interleaved(&mut self, samples: &[f32]) {
        for &sample in samples {
            self.peak = self.peak.max(sample.abs());
            let channel = &mut self.channels[self.next_channel];
            let weighted = channel
                .high_pass
                .process(channel.shelf.process(f64::from(sample)));
            channel.sum_squares += weighted * weighted;
            self.next_channel += 1;
            if self.next_channel == self.channels.len() {
                self.next_channel = 0;
                self.finish_frame();
            }
        }
    }

    fn finish_frame(&mut self) {
        self.sub_block_frames += 1;
        if self.sub_block_frames < SUB_BLOCK_FRAMES {
            return;
        }
        self.sub_block_frames = 0;
        let power = self
            .channels
            .iter_mut()
            .map(|channel| std::mem::take(&mut channel.sum_squares) / SUB_BLOCK_FRAMES as f64)
            .sum::<f64>();
        self.recent_sub_blocks[self.sub_blocks_seen % SUB_BLOCKS_PER_BLOCK] = power;
        self.sub_blocks_seen += 1;
        if self.sub_blocks_seen >= SUB_BLOCKS_PER_BLOCK {
            self.block_powers
                .push(self.recent_sub_blocks.iter().sum::<f64>() / SUB_BLOCKS_PER_BLOCK as f64);
        }
    }

    pub fn integrated_lufs(&self) -> Option<f32> {
        let absolute = power_from_lufs(ABSOLUTE_GATE_LUFS);
        let relative = power_from_lufs(
            lufs_from_power(mean_above(&self.block_powers, absolute)?) + RELATIVE_GATE_LU,
        );
        let gated = mean_above(&self.block_powers, absolute.max(relative))?;
        Some(lufs_from_power(gated) as f32)
    }

    pub fn peak_dbfs(&self) -> f32 {
        if self.peak > 0.0 {
            20.0 * self.peak.log10()
        } else {
            f32::NEG_INFINITY
        }
    }
}

fn mean_above(powers: &[f64], threshold: f64) -> Option<f64> {
    let (sum, count) = powers
        .iter()
        .filter(|&&power| power > threshold)
        .fold((0.0, 0usize), |(sum, count), power| {
            (sum + power, count + 1)
        });
    (count > 0).then(|| sum / count as f64)
}

fn lufs_from_power(power: f64) -> f64 {
    -0.691 + 10.0 * power.log10()
}

fn power_from_lufs(lufs: f64) -> f64 {
    10f64.powf((lufs + 0.691) / 10.0)
}

pub fn auto_gain_db(integrated_lufs: Option<f32>, peak_dbfs: f32) -> Option<f32> {
    let lufs = integrated_lufs.filter(|lufs| *lufs >= AUTO_GAIN_MIN_INPUT_LUFS)?;
    let want = AUTO_GAIN_TARGET_LUFS - lufs;
    let headroom = AUTO_GAIN_PEAK_CEILING_DBFS - peak_dbfs;
    let gain = want.min(headroom).clamp(AUTO_GAIN_MIN_DB, AUTO_GAIN_MAX_DB);
    (gain.abs() >= AUTO_GAIN_DEAD_ZONE_DB).then_some(gain)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f32 = 48_000.0;

    fn sine(frequency: f32, amplitude: f32, seconds: f32) -> Vec<f32> {
        let frames = (seconds * RATE) as usize;
        (0..frames)
            .map(|i| amplitude * (2.0 * std::f32::consts::PI * frequency * i as f32 / RATE).sin())
            .collect()
    }

    fn interleave(left: &[f32], right: &[f32]) -> Vec<f32> {
        left.iter().zip(right).flat_map(|(l, r)| [*l, *r]).collect()
    }

    fn measure(channels: usize, samples: &[f32]) -> LoudnessMeter {
        let mut meter = LoudnessMeter::new(channels);
        meter.push_interleaved(samples);
        meter
    }

    fn stereo_sine() -> Vec<f32> {
        let tone = sine(1_000.0, 0.1, 5.0);
        interleave(&tone, &tone)
    }

    #[test]
    fn full_scale_997_hz_reads_minus_3_01() {
        let tone = sine(997.0, 1.0, 5.0);
        let silent = vec![0.0; tone.len()];
        let lufs = measure(2, &interleave(&tone, &silent))
            .integrated_lufs()
            .unwrap();
        assert!((lufs + 3.01).abs() < 0.05, "{lufs}");
    }

    #[test]
    fn stereo_sine_reads_minus_20() {
        let lufs = measure(2, &stereo_sine()).integrated_lufs().unwrap();
        assert!((lufs + 20.0).abs() < 0.2, "{lufs}");
    }

    #[test]
    fn single_channel_is_3_db_lower_and_matches_mono() {
        let tone = sine(1_000.0, 0.1, 5.0);
        let silent = vec![0.0; tone.len()];
        let both = measure(2, &stereo_sine()).integrated_lufs().unwrap();
        let one = measure(2, &interleave(&tone, &silent))
            .integrated_lufs()
            .unwrap();
        let mono = measure(1, &tone).integrated_lufs().unwrap();
        assert!((both - one - 3.0103).abs() < 0.01, "{both} {one}");
        assert!((mono - one).abs() < 1e-4, "{mono} {one}");
    }

    #[test]
    fn silence_and_short_input_have_no_loudness() {
        assert_eq!(measure(2, &vec![0.0; 96_000 * 5]).integrated_lufs(), None);
        let short = sine(1_000.0, 0.5, 0.39);
        assert_eq!(measure(1, &short).integrated_lufs(), None);
        assert_eq!(LoudnessMeter::new(2).integrated_lufs(), None);
        assert_eq!(LoudnessMeter::new(2).peak_dbfs(), f32::NEG_INFINITY);
    }

    #[test]
    fn silent_gap_is_gated_out() {
        let tone = sine(1_000.0, 0.1, 10.0);
        let mut gapped = tone.clone();
        gapped.extend(std::iter::repeat_n(0.0, 480_000));
        gapped.extend(&tone);
        let alone = measure(1, &tone).integrated_lufs().unwrap();
        let with_gap = measure(1, &gapped).integrated_lufs().unwrap();
        assert!((alone - with_gap).abs() < 0.1, "{alone} {with_gap}");
    }

    #[test]
    fn peak_is_sample_peak() {
        let peak = measure(1, &sine(1_000.0, 0.5, 1.0)).peak_dbfs();
        assert!((peak + 6.0206).abs() < 0.01, "{peak}");
    }

    #[test]
    fn chunking_does_not_change_results() {
        let tone = sine(440.0, 0.3, 3.0);
        let noise = sine(3_000.0, 0.05, 3.0);
        let samples = interleave(&tone, &noise);
        let reference = measure(2, &samples);
        for chunk in [4_800, 7] {
            let mut meter = LoudnessMeter::new(2);
            for part in samples.chunks(chunk) {
                meter.push_interleaved(part);
            }
            let a = meter.integrated_lufs().unwrap();
            let b = reference.integrated_lufs().unwrap();
            assert!((a - b).abs() < 1e-4, "{chunk}: {a} {b}");
            assert!((meter.peak_dbfs() - reference.peak_dbfs()).abs() < 1e-4);
        }
    }

    #[test]
    fn auto_gain() {
        let close = |actual: Option<f32>, expected: f32| {
            actual.is_some_and(|actual| (actual - expected).abs() < 1e-4)
        };
        assert!(close(auto_gain_db(Some(-30.0), -20.0), 14.0));
        assert!(close(auto_gain_db(Some(-30.0), -4.0), 3.0));
        assert!(close(auto_gain_db(Some(-8.0), -1.5), -8.0));
        assert_eq!(auto_gain_db(Some(-16.3), -10.0), None);
        assert!(close(auto_gain_db(Some(-40.0), -40.0), 15.0));
        assert_eq!(auto_gain_db(Some(-61.0), -50.0), None);
        assert_eq!(auto_gain_db(None, f32::NEG_INFINITY), None);
    }

    #[test]
    fn matches_ffmpeg_ebur128_on_pink_noise() {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut filters = [[0.0f32; 3]; 2];
        let samples = (0..48_000 * 10 * 2)
            .map(|i| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let white = (state >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0;
                let b = &mut filters[i % 2];
                b[0] = 0.99765 * b[0] + white * 0.099_046;
                b[1] = 0.963 * b[1] + white * 0.296_516_4;
                b[2] = 0.57 * b[2] + white * 1.052_691_3;
                0.05 * (b[0] + b[1] + b[2] + white * 0.1848)
            })
            .collect::<Vec<_>>();
        let ours = measure(2, &samples).integrated_lufs().unwrap();
        let ffmpeg = crate::voice_level::measure(&samples, 2, "anull")
            .unwrap()
            .unwrap();
        assert!((ours - ffmpeg).abs() < 0.3, "{ours} {ffmpeg}");
    }
}
