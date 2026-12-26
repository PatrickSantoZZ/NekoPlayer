//! printf formatting with the arguments taken from an A64 va_list or A64
//! variadic registers: the x86 vprintf family cannot read an A64 va_list.

use std::ffi::CStr;

/// Source of the variadic arguments.
pub trait Args {
    fn int(&mut self) -> u64;
    fn float(&mut self) -> f64;
}

/// An A64 va_list: { __stack, __gr_top, __vr_top, __gr_offs, __vr_offs }.
pub struct VaList(pub u64);

impl Args for VaList {
    fn int(&mut self) -> u64 {
        let p = self.0;
        let gr_offs = unsafe { *((p + 24) as *const i32) };
        if gr_offs < 0 {
            let top = unsafe { *((p + 8) as *const u64) };
            unsafe { *((p + 24) as *mut i32) = gr_offs + 8 };
            unsafe { *((top as i64 + gr_offs as i64) as *const u64) }
        } else {
            self.stack()
        }
    }
    fn float(&mut self) -> f64 {
        let p = self.0;
        let vr_offs = unsafe { *((p + 28) as *const i32) };
        let bits = if vr_offs < 0 {
            let top = unsafe { *((p + 16) as *const u64) };
            unsafe { *((p + 28) as *mut i32) = vr_offs + 16 };
            unsafe { *((top as i64 + vr_offs as i64) as *const u64) }
        } else {
            self.stack()
        };
        f64::from_bits(bits)
    }
}

impl VaList {
    fn stack(&mut self) -> u64 {
        let p = self.0;
        let s = unsafe { *(p as *const u64) };
        unsafe { *(p as *mut u64) = s + 8 };
        unsafe { *(s as *const u64) }
    }
}

/// Formats C `fmt` (a guest pointer) with `args`.
pub fn format(fmt: u64, args: &mut dyn Args) -> Vec<u8> {
    let f = unsafe { CStr::from_ptr(fmt as *const std::ffi::c_char) }.to_bytes();
    let mut out = Vec::with_capacity(f.len() + 32);
    let mut i = 0;
    while i < f.len() {
        let c = f[i];
        i += 1;
        if c != b'%' {
            out.push(c);
            continue;
        }
        let (mut left, mut plus, mut space, mut alt, mut zero) = (false, false, false, false, false);
        while i < f.len() {
            match f[i] {
                b'-' => left = true,
                b'+' => plus = true,
                b' ' => space = true,
                b'#' => alt = true,
                b'0' => zero = true,
                _ => break,
            }
            i += 1;
        }
        let mut width = 0usize;
        if i < f.len() && f[i] == b'*' {
            let w = args.int() as i32;
            if w < 0 {
                left = true;
            }
            width = w.unsigned_abs() as usize;
            i += 1;
        } else {
            while i < f.len() && f[i].is_ascii_digit() {
                width = width * 10 + (f[i] - b'0') as usize;
                i += 1;
            }
        }
        let mut prec: Option<usize> = None;
        if i < f.len() && f[i] == b'.' {
            i += 1;
            if i < f.len() && f[i] == b'*' {
                let p = args.int() as i32;
                prec = (p >= 0).then_some(p as usize);
                i += 1;
            } else {
                let mut p = 0;
                while i < f.len() && f[i].is_ascii_digit() {
                    p = p * 10 + (f[i] - b'0') as usize;
                    i += 1;
                }
                prec = Some(p);
            }
        }
        // Length modifiers: everything integer is read as 64 bits and narrowed.
        let mut len = 0u8; // 0 int, 1 hh, 2 h, 3 long/ll/z/j/t
        while i < f.len() && b"hlLqjzt".contains(&f[i]) {
            len = match (f[i], len) {
                (b'h', 2) => 1,
                (b'h', _) => 2,
                _ => 3,
            };
            i += 1;
        }
        if i >= f.len() {
            break;
        }
        let conv = f[i];
        i += 1;
        let body: Vec<u8> = match conv {
            b'%' => b"%".to_vec(),
            b'd' | b'i' => {
                let v = args.int();
                let v: i64 = match len {
                    1 => v as i8 as i64,
                    2 => v as i16 as i64,
                    3 => v as i64,
                    _ => v as i32 as i64,
                };
                let mut s = v.unsigned_abs().to_string();
                if let Some(p) = prec {
                    while s.len() < p {
                        s.insert(0, '0');
                    }
                }
                let sign = if v < 0 { "-" } else if plus { "+" } else if space { " " } else { "" };
                pad_num(sign, s, width, left, zero && prec.is_none())
            }
            b'u' | b'x' | b'X' | b'o' => {
                let v = args.int();
                let v: u64 = match len {
                    1 => v as u8 as u64,
                    2 => v as u16 as u64,
                    3 => v,
                    _ => v as u32 as u64,
                };
                let mut s = match conv {
                    b'u' => v.to_string(),
                    b'x' => format!("{v:x}"),
                    b'X' => format!("{v:X}"),
                    _ => format!("{v:o}"),
                };
                if let Some(p) = prec {
                    while s.len() < p {
                        s.insert(0, '0');
                    }
                }
                let prefix = match conv {
                    b'x' if alt && v != 0 => "0x",
                    b'X' if alt && v != 0 => "0X",
                    b'o' if alt => "0",
                    _ => "",
                };
                pad_num(prefix, s, width, left, zero && prec.is_none())
            }
            b'p' => pad_num("0x", format!("{:x}", args.int()), width, left, false),
            b'c' => pad(vec![args.int() as u8], width, left),
            b's' => {
                let p = args.int();
                let mut s = if p == 0 {
                    b"(null)".to_vec()
                } else {
                    unsafe { CStr::from_ptr(p as *const std::ffi::c_char) }.to_bytes().to_vec()
                };
                if let Some(pr) = prec {
                    s.truncate(pr);
                }
                pad(s, width, left)
            }
            b'f' | b'F' | b'e' | b'E' | b'g' | b'G' | b'a' | b'A' => {
                let v = args.float();
                let p = prec.unwrap_or(6);
                let mut s = match conv {
                    b'f' | b'F' => format!("{:.*}", p, v.abs()),
                    b'e' | b'E' => c_exp(v.abs(), p),
                    b'a' | b'A' => format!("{:e}", v.abs()),
                    _ => c_general(v.abs(), if p == 0 { 1 } else { p }, alt),
                };
                if v.is_nan() {
                    s = "nan".into();
                } else if v.is_infinite() {
                    s = "inf".into();
                }
                if conv.is_ascii_uppercase() {
                    s = s.to_uppercase();
                }
                let neg = v.is_sign_negative() && !v.is_nan();
                let sign = if neg { "-" } else if plus { "+" } else if space { " " } else { "" };
                pad_num(sign, s, width, left, zero && v.is_finite())
            }
            b'n' => {
                args.int(); // %n: not supported, skipped
                Vec::new()
            }
            other => vec![b'%', other],
        };
        out.extend(body);
    }
    out
}

fn pad(s: Vec<u8>, width: usize, left: bool) -> Vec<u8> {
    if s.len() >= width {
        return s;
    }
    let fill = vec![b' '; width - s.len()];
    if left { [s, fill].concat() } else { [fill, s].concat() }
}

fn pad_num(prefix: &str, digits: String, width: usize, left: bool, zero: bool) -> Vec<u8> {
    let len = prefix.len() + digits.len();
    if len >= width {
        return format!("{prefix}{digits}").into_bytes();
    }
    let n = width - len;
    if left {
        format!("{prefix}{digits}{}", " ".repeat(n)).into_bytes()
    } else if zero {
        format!("{prefix}{}{digits}", "0".repeat(n)).into_bytes()
    } else {
        format!("{}{prefix}{digits}", " ".repeat(n)).into_bytes()
    }
}

/// C's %e: d.ddde+XX (at least two exponent digits).
fn c_exp(v: f64, p: usize) -> String {
    let s = format!("{:.*e}", p, v);
    let (m, e) = s.split_once('e').unwrap();
    let e: i32 = e.parse().unwrap();
    format!("{m}e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs())
}

/// C's %g.
fn c_general(v: f64, p: usize, alt: bool) -> String {
    if v == 0.0 {
        return "0".into();
    }
    let exp = v.log10().floor() as i32;
    let mut s = if exp < -4 || exp >= p as i32 { c_exp(v, p - 1) } else { format!("{:.*}", (p as i32 - 1 - exp).max(0) as usize, v) };
    if !alt {
        // strip trailing zeros of the fraction
        if let Some((m, e)) = s.clone().split_once('e') {
            let m = m.trim_end_matches('0').trim_end_matches('.');
            s = format!("{m}e{e}");
        } else if s.contains('.') {
            s = s.trim_end_matches('0').trim_end_matches('.').to_owned();
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    struct V(Vec<u64>, Vec<f64>);
    impl Args for V {
        fn int(&mut self) -> u64 {
            self.0.remove(0)
        }
        fn float(&mut self) -> f64 {
            self.1.remove(0)
        }
    }

    #[test]
    fn formats_like_c() {
        let cases: &[(&[u8], Vec<u64>, Vec<f64>, &str)] = &[
            (b"x=%d y=%5d z=%-4d|\0", vec![(-7i64) as u64, 42, 3], vec![], "x=-7 y=   42 z=3   |"),
            (b"%08.3f %e %g %g\0", vec![], vec![3.14159, 12345.678, 0.0001, 1e20], "0003.142 1.234568e+04 0.0001 1e+20"),
            (b"%s/%.2s %c %x %#X %lld %zu\0", vec![b"abc\0".as_ptr() as u64, b"xyz\0".as_ptr() as u64, b'Q' as u64, 255, 255, u64::MAX, 7], vec![], "abc/xy Q ff 0XFF -1 7"),
            (b"%% %p\0", vec![0x1234], vec![], "% 0x1234"),
        ];
        for (fmt, ints, floats, want) in cases {
            let mut a = V(ints.clone(), floats.clone());
            let got = format(fmt.as_ptr() as u64, &mut a);
            assert_eq!(String::from_utf8(got).unwrap(), *want);
        }
    }
}
