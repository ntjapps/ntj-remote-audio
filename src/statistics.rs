//! Sums up measured times.

/// Many measured values, in milliseconds.
#[derive(Clone, Debug, Default)]
pub struct Values(Vec<f64>);

impl Values {
    pub fn add(&mut self, value: f64) {
        self.0.push(value);
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The value that the given part (0 to 1) of all values does not exceed.
    pub fn quantile(&self, part: f64) -> Option<f64> {
        let mut sorted = self.0.clone();
        sorted.sort_by(f64::total_cmp);
        let place = (part.clamp(0.0, 1.0) * sorted.len() as f64).ceil() as usize;
        sorted.get(place.max(1) - 1).copied()
    }
}

/// Typical value, 99 of 100, and the highest.
impl std::fmt::Display for Values {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.quantile(0.5), self.quantile(0.99), self.quantile(1.0)) {
            (Some(middle), Some(most), Some(highest)) => {
                write!(f, "typical {middle:.2} ms, 99% below {most:.2} ms, highest {highest:.2} ms")
            }
            _ => f.write_str("nothing measured"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_quantiles() {
        let mut values = Values::default();
        assert_eq!((values.quantile(0.5), values.to_string().as_str()), (None, "nothing measured"));
        for n in (1..=100).rev() {
            values.add(f64::from(n));
        }
        assert_eq!([0.0, 0.5, 0.99, 1.0].map(|part| values.quantile(part)), [1.0, 50.0, 99.0, 100.0].map(Some));
        assert_eq!(values.to_string(), "typical 50.00 ms, 99% below 99.00 ms, highest 100.00 ms");
    }
}
