//! One way to write each kind of figure, everywhere in the window.

use espion_calib::Mac;

/// A count with thousands separators: `74,089`.
pub fn count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// A share `n` of `of`, as a percentage to one decimal: `0 %`, `<0.1 %`, `0.4 %`, `12.0 %`,
/// `100 %`; `—` when there is nothing to share.
pub fn share(n: u64, of: u64) -> String {
    if of == 0 {
        return "—".to_owned();
    }
    percent(n as f64 / of as f64)
}

/// A fraction (0–1) as a percentage, as [`share`].
pub fn percent(f: f64) -> String {
    let p = f * 100.0;
    if p == 0.0 {
        "0 %".to_owned()
    } else if p < 0.1 {
        "<0.1 %".to_owned()
    } else if p >= 99.95 {
        "100 %".to_owned()
    } else {
        format!("{p:.1} %")
    }
}

/// A signed figure with `decimals`, a true minus sign and no negative zero: `−0.512`.
pub fn signed(v: f64, decimals: usize) -> String {
    let s = format!("{v:.decimals$}");
    match s.strip_prefix('-') {
        Some(rest) if rest.chars().any(|c| c.is_ascii_digit() && c != '0') => format!("−{rest}"),
        Some(rest) => rest.to_owned(),
        None => s,
    }
}

/// A duration in ms from ns, to a precision that suits it: `0.42 ms`, `4.1 ms`, `120 ms`.
pub fn ms(ns: i64) -> String {
    let m = ns as f64 * 1e-6;
    if m.abs() < 1.0 {
        format!("{m:.2} ms")
    } else if m.abs() < 100.0 {
        format!("{m:.1} ms")
    } else {
        format!("{m:.0} ms")
    }
}

/// A clock offset in ns, signed, in the unit that suits it: `+16 ns`, `−4.2 µs`, `+1.3 ms`.
pub fn offset(ns: i64) -> String {
    let sign = if ns < 0 { "−" } else { "+" };
    let a = ns.unsigned_abs() as f64;
    if a < 1e3 {
        format!("{sign}{a:.0} ns")
    } else if a < 1e6 {
        format!("{sign}{:.1} µs", a * 1e-3)
    } else {
        format!("{sign}{:.1} ms", a * 1e-6)
    }
}

/// A replay time, `m:ss.s`.
pub fn clock(ns: u64) -> String {
    let tenths = (ns + 50_000_000) / 100_000_000;
    format!("{}:{:02}.{}", tenths / 600, tenths / 10 % 60, tenths % 10)
}

/// A replay time to the millisecond, `m:ss.sss`: frame sets come every few ms.
pub fn clock_ms(ns: u64) -> String {
    let ms = (ns + 500_000) / 1_000_000;
    format!("{}:{:02}.{:03}", ms / 60_000, ms / 1000 % 60, ms % 1000)
}

/// Pixels: `0.063 px`.
pub fn px(v: f64) -> String {
    format!("{v:.3} px")
}

/// A temperature given in m°C, to the degree (the sensor is no better).
pub fn celsius(mc: i32) -> String {
    format!("{:.0} °C", f64::from(mc) / 1000.0)
}

/// The last three bytes of a MAC: enough to tell boards of one maker apart.
pub fn short_mac(mac: Mac) -> String {
    let m = mac.0;
    format!("{:02x}:{:02x}:{:02x}", m[3], m[4], m[5])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn figures() {
        assert_eq!(count(0), "0");
        assert_eq!(count(999), "999");
        assert_eq!(count(74089), "74,089");
        assert_eq!(count(1234567), "1,234,567");
        assert_eq!(share(1, 0), "—");
        assert_eq!(share(0, 10), "0 %");
        assert_eq!(share(1, 2000), "<0.1 %");
        assert_eq!(share(1, 200), "0.5 %");
        assert_eq!(share(10, 10), "100 %");
        assert_eq!(share(1, 3), "33.3 %");
        assert_eq!(signed(-0.0001, 3), "0.000");
        assert_eq!(signed(-0.5124, 3), "−0.512");
        assert_eq!(signed(1.25, 2), "1.25");
        assert_eq!(ms(4_060_000), "4.1 ms");
        assert_eq!(ms(420_000), "0.42 ms");
        assert_eq!(offset(16), "+16 ns");
        assert_eq!(offset(-4200), "−4.2 µs");
        assert_eq!(clock(9_996_000_000), "0:10.0");
        assert_eq!(clock(64_200_000_000), "1:04.2");
    }
}
