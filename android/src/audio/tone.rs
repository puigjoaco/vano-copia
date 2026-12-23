//! Solo en el APK de la sonda del AVD. No se guarda ni exporta PCM.
use super::speaker::log;
#[derive(Default)]
pub(super) struct Tone {
    n: usize,
    sum: f64,
    power: f64,
    last: i16,
    count: u32,
    channels: f64,
}
impl Tone {
    pub(super) fn sample(&mut self, pcm: &[i16; 960]) {
        for frame in pcm.as_chunks::<2>().0 {
            self.count += u32::from(self.last < 0 && frame[0] >= 0);
            self.last = frame[0];
            self.n += 1;
            self.power += f64::from(frame[0]).powi(2);
            self.sum += f64::from(frame[1]).powi(2);
            self.channels += f64::from(frame[0]) * f64::from(frame[1]);
        }
        if self.n == 48000 {
            log(format!(
                "sonda hz={} rms_l={:.1} rms_r={:.1} corr={:.4}",
                self.count,
                (self.power / 48000.).sqrt(),
                (self.sum / 48000.).sqrt(),
                self.channels / (self.power * self.sum).sqrt().max(1.)
            ));
            *self = Self {
                last: self.last,
                ..Default::default()
            };
        }
    }
}
