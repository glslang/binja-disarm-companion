#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SymbolKind {
    Function,
    Data,
    Infer,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SymbolSource {
    Companion,
    Nm,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct SymbolRecord {
    pub(crate) address: u64,
    pub(crate) kind: SymbolKind,
    pub(crate) name: String,
    source: SymbolSource,
}

impl SymbolRecord {
    pub(crate) fn is_discovered_function(&self) -> bool {
        if self.source != SymbolSource::Companion {
            return false;
        }
        self.name.strip_prefix("_func_").and_then(parse_address) == Some(self.address)
    }
}

#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct ParseReport {
    pub(crate) symbols: Vec<SymbolRecord>,
    pub(crate) ignored: usize,
    pub(crate) rejected: usize,
}

pub(crate) fn parse_symbol_file(input: &str) -> ParseReport {
    let mut report = ParseReport::default();

    for line in input.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }

        if line.contains('|') {
            parse_companion_record(line, &mut report);
        } else {
            parse_nm_record(line, &mut report);
        }
    }

    report
}

fn parse_companion_record(line: &str, report: &mut ParseReport) {
    let Some((raw_address, raw_name)) = line.split_once('|') else {
        report.rejected += 1;
        return;
    };
    let (Some(address), name) = (parse_address(raw_address), raw_name.trim()) else {
        report.rejected += 1;
        return;
    };
    if name.is_empty() || name.contains('\0') {
        report.rejected += 1;
        return;
    }

    report.symbols.push(SymbolRecord {
        address,
        kind: SymbolKind::Infer,
        name: name.to_owned(),
        source: SymbolSource::Companion,
    });
}

fn parse_nm_record(line: &str, report: &mut ParseReport) {
    let mut fields = line.split_whitespace();
    let Some(address) = fields.next().and_then(parse_address) else {
        report.rejected += 1;
        return;
    };
    let Some(raw_kind) = fields.next() else {
        report.rejected += 1;
        return;
    };
    let kind = match parse_nm_kind(raw_kind) {
        Some(kind) => kind,
        None if is_ignored_nm_kind(raw_kind) => {
            report.ignored += 1;
            return;
        }
        None => {
            report.rejected += 1;
            return;
        }
    };
    let name = fields.collect::<Vec<_>>().join(" ");
    if name.is_empty() || name.contains('\0') {
        report.rejected += 1;
        return;
    }

    report.symbols.push(SymbolRecord {
        address,
        kind,
        name,
        source: SymbolSource::Nm,
    });
}

fn parse_address(raw: &str) -> Option<u64> {
    let raw = raw.trim_end_matches(':');
    let raw = raw.rsplit_once(':').map_or(raw, |(_, address)| address);
    let raw = raw
        .strip_prefix("0x")
        .or_else(|| raw.strip_prefix("0X"))
        .unwrap_or(raw);
    (!raw.is_empty())
        .then(|| u64::from_str_radix(raw, 16).ok())
        .flatten()
}

fn parse_nm_kind(raw: &str) -> Option<SymbolKind> {
    if matches!(raw, "T" | "t" | "W" | "w")
        || raw.eq_ignore_ascii_case("function")
        || raw.eq_ignore_ascii_case("func")
        || raw.eq_ignore_ascii_case("code")
    {
        Some(SymbolKind::Function)
    } else if matches!(
        raw,
        "A" | "a"
            | "B"
            | "b"
            | "C"
            | "c"
            | "D"
            | "d"
            | "G"
            | "g"
            | "R"
            | "r"
            | "S"
            | "s"
            | "V"
            | "v"
    ) || raw.eq_ignore_ascii_case("data")
        || raw.eq_ignore_ascii_case("object")
    {
        Some(SymbolKind::Data)
    } else {
        None
    }
}

fn is_ignored_nm_kind(raw: &str) -> bool {
    matches!(raw, "U" | "u" | "N" | "n" | "?")
}

#[cfg(test)]
mod tests {
    use super::{parse_symbol_file, SymbolKind, SymbolSource};

    #[test]
    fn parses_real_disarm_companion_records() {
        let input = r#"
            0xfffffff007976f88|_vnode_pager_ops
            0xfffffff007e68000|_func_0xfffffff007e68000
            0xfffffff008368624|ulock_wait    
            0xfffffff007ee729c|
        "#;
        let report = parse_symbol_file(input);

        assert_eq!(report.symbols.len(), 3);
        assert_eq!(report.rejected, 1);
        assert_eq!(report.symbols[0].address, 0xffff_fff0_0797_6f88);
        assert_eq!(report.symbols[0].kind, SymbolKind::Infer);
        assert_eq!(report.symbols[0].source, SymbolSource::Companion);
        assert_eq!(report.symbols[2].name, "ulock_wait");
        assert!(report.symbols[1].is_discovered_function());
        assert!(!report.symbols[0].is_discovered_function());
    }

    #[test]
    fn does_not_treat_mismatched_or_nm_names_as_discovered_functions() {
        let input = "0x1000|_func_0x2000\n1000 T _func_0x1000\n";
        let report = parse_symbol_file(input);

        assert!(report
            .symbols
            .iter()
            .all(|record| !record.is_discovered_function()));
    }

    #[test]
    fn retains_nm_as_a_secondary_format() {
        let input = "0000000100003f90 T _main\n0x100004020 d global_counter\n";
        let report = parse_symbol_file(input);

        assert_eq!(report.symbols.len(), 2);
        assert_eq!(report.symbols[0].kind, SymbolKind::Function);
        assert_eq!(report.symbols[1].kind, SymbolKind::Data);
        assert_eq!(report.rejected, 0);
    }
}
