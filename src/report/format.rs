use std::fmt::Write;

pub fn ascii_table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let widths: Vec<usize> = headers
        .iter()
        .enumerate()
        .map(|(i, h)| {
            rows.iter()
                .filter_map(|row| row.get(i))
                .map(String::len)
                .fold(h.len(), usize::max)
        })
        .collect();
    let border = format!(
        "+{}+\n",
        widths
            .iter()
            .map(|w| "-".repeat(w + 2))
            .collect::<Vec<_>>()
            .join("+")
    );
    let mut table = String::new();
    let row = |table: &mut String, cells: &[&str], header: bool| {
        table.push('|');
        for (i, width) in widths.iter().enumerate() {
            let cell = cells.get(i).copied().unwrap_or("");
            let spaces = " ".repeat(width - cell.len());
            if !header && i > 0 && headers[i] != "Price" {
                write!(table, " {spaces}{cell} |").unwrap();
            } else {
                write!(table, " {cell}{spaces} |").unwrap();
            }
        }
        table.push('\n');
    };
    table.push_str(&border);
    row(&mut table, headers, true);
    table.push_str(&border);
    for values in rows {
        row(
            &mut table,
            &values.iter().map(String::as_str).collect::<Vec<_>>(),
            false,
        );
    }
    table.push_str(&border);
    table
}

pub(super) fn number(value: i128, human: bool) -> String {
    if (-999..=999).contains(&value) {
        return value.to_string();
    }
    let sign = if value < 0 { "-" } else { "" };
    let magnitude = value.unsigned_abs();
    if !human {
        let digits = magnitude.to_string();
        let mut result = String::from(sign);
        for (index, byte) in digits.bytes().enumerate() {
            if index > 0 && (digits.len() - index).is_multiple_of(3) {
                result.push(',');
            }
            result.push(char::from(byte));
        }
        return result;
    }

    let units = ["K", "M", "B", "T", "P", "E"];
    let mut divisor = 1000;
    for (i, unit) in units.iter().enumerate() {
        let whole = magnitude / divisor;
        let hundredths = ((magnitude % divisor) + divisor / 200) / (divisor / 100);
        let whole = whole + hundredths / 100;
        if whole < 1000 || i + 1 == units.len() {
            let fraction = hundredths % 100;
            let fraction = if fraction == 0 {
                String::new()
            } else {
                format!(".{fraction:02}").trim_end_matches('0').to_owned()
            };
            return format!("{sign}{whole}{fraction}{unit}");
        }
        divisor *= 1000;
    }
    unreachable!()
}

pub(super) fn token_pair(total: Option<i64>, details: Option<i64>, human: bool) -> String {
    let fmt = |v: Option<i64>| {
        v.map(|v| number(i128::from(v), human))
            .unwrap_or_else(|| "-".into())
    };
    format!("{} ( {} )", fmt(total), fmt(details))
}

pub(super) fn duration(start: i64, end: Option<i64>) -> String {
    let Some(end) = end.filter(|n| *n >= start) else {
        return "-".into();
    };
    let millis = i128::from(end) - i128::from(start);
    let (value, unit) = if millis >= 60_000 {
        (millis as f64 / 60000.0, "minute")
    } else {
        (millis as f64 / 1000.0, "second")
    };
    let s = format!("{value:.2}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    let plural = if s == "1" { "" } else { "s" };
    format!("{s} {unit}{plural}")
}
