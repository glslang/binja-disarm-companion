mod symbol_file;

use std::{collections::HashSet, fs::File, io::BufReader, path::Path, sync::Mutex};

use binaryninja::{
    binary_view::{BinaryView, BinaryViewExt},
    command::{register_command, Command},
    interaction::{
        get_open_filename_input, run_progress_dialog, show_message_box, MessageBoxButtonSet,
        MessageBoxIcon,
    },
    logger::{bn_log, BnLogLevel, Logger},
    symbol::{SymbolBuilder, SymbolType},
};
#[cfg(test)]
use symbol_file::parse_symbol_file;
use symbol_file::{parse_symbol_reader, ParseReaderError, ParseReport, SymbolKind, SymbolRecord};

const LOG_NAME: &str = "DISARM Companion";
const COMMAND_NAME: &str = "DISARM Companion\\Import Companion...";
const PROGRESS_TOTAL: usize = 10_000;
const PARSE_PROGRESS_SPAN: usize = 4_000;
const IMPORT_PROGRESS_SPAN: usize = PROGRESS_TOTAL - PARSE_PROGRESS_SPAN;

struct ImportCompanionCommand;

impl Command for ImportCompanionCommand {
    fn action(&self, view: &BinaryView) {
        let Some(path) = get_open_filename_input("Select a DISARM companion file", "All files (*)")
        else {
            return;
        };

        let operation_result = Mutex::new(None);
        let dialog_result = run_progress_dialog("Importing DISARM companion", true, |progress| {
            let result = import_symbol_file(view, &path, progress.as_ref());
            *lock_unpoisoned(&operation_result) = Some(result);
        });

        let Some(result) = lock_unpoisoned(&operation_result).take() else {
            report_cancelled(view, "Import cancelled before reading the companion file.");
            return;
        };
        let (parsed, address_mode, mut summary) = match result {
            ImportOperationResult::Imported {
                parsed,
                address_mode,
                summary,
            } => (parsed, address_mode, summary),
            ImportOperationResult::ReadError(error) => {
                report_error(view, &format!("Could not read {}: {error}", path.display()));
                return;
            }
            ImportOperationResult::NoSymbols => {
                report_error(
                    view,
                    "No supported symbols were found. DISARM companion records must use `0xADDRESS|symbol_name`.",
                );
                return;
            }
            ImportOperationResult::CancelledDuringParsing => {
                report_cancelled(view, "Import cancelled before applying any entries.");
                return;
            }
        };
        summary.cancelled |= dialog_result.is_err();

        let applied = summary.named_functions + summary.created_functions + summary.data;
        if applied > 0 {
            view.update_analysis();
        }

        let status = if summary.cancelled {
            "Import cancelled after applying"
        } else {
            "Imported"
        };
        let address_note = match address_mode {
            AddressMode::Direct => "using companion addresses directly",
            AddressMode::Rebased => "after applying the BinaryView rebase",
        };
        let message = format!(
            "{status} {applied} entries: {} named functions, {} new function starts, and {} data labels ({address_note}); {} discovered starts already existed. Skipped {} unsupported/malformed lines, {} duplicate addresses, {} addresses outside mapped segments, and {} function starts that could not be created.",
            summary.named_functions,
            summary.created_functions,
            summary.data,
            summary.existing_functions,
            parsed.ignored + parsed.rejected,
            summary.duplicates,
            summary.outside_view,
            summary.failed_functions,
        );
        view_logger(view).log(BnLogLevel::InfoLog, &message);
        show_message_box(
            LOG_NAME,
            &message,
            MessageBoxButtonSet::OKButtonSet,
            MessageBoxIcon::InformationIcon,
        );
    }

    fn valid(&self, view: &BinaryView) -> bool {
        view.default_arch()
            .is_some_and(|architecture| is_supported_architecture(&architecture.name()))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AddressMode {
    Direct,
    Rebased,
}

#[derive(Debug, Default)]
struct ImportSummary {
    named_functions: usize,
    created_functions: usize,
    existing_functions: usize,
    failed_functions: usize,
    data: usize,
    duplicates: usize,
    outside_view: usize,
    cancelled: bool,
}

#[derive(Debug)]
enum ImportOperationResult {
    Imported {
        parsed: ParseReport,
        address_mode: AddressMode,
        summary: ImportSummary,
    },
    ReadError(std::io::Error),
    NoSymbols,
    CancelledDuringParsing,
}

fn import_symbol_file(
    view: &BinaryView,
    path: &Path,
    progress: &dyn Fn(usize, usize) -> Result<(), ()>,
) -> ImportOperationResult {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) => return ImportOperationResult::ReadError(error),
    };
    let total_bytes = file
        .metadata()
        .ok()
        .and_then(|metadata| usize::try_from(metadata.len()).ok())
        .unwrap_or(usize::MAX);
    let parsed = match parse_symbol_reader(BufReader::new(file), total_bytes, &|current, total| {
        report_phase_progress(progress, current, total, 0, PARSE_PROGRESS_SPAN)
    }) {
        Ok(parsed) => parsed,
        Err(ParseReaderError::Io(error)) => return ImportOperationResult::ReadError(error),
        Err(ParseReaderError::Cancelled) => {
            return ImportOperationResult::CancelledDuringParsing;
        }
    };

    if parsed.symbols.is_empty() {
        return ImportOperationResult::NoSymbols;
    }

    let address_mode = choose_address_mode(view, &parsed.symbols);
    let summary = import_symbols(view, &parsed.symbols, address_mode, &|current, total| {
        report_phase_progress(
            progress,
            current,
            total,
            PARSE_PROGRESS_SPAN,
            IMPORT_PROGRESS_SPAN,
        )
    });

    ImportOperationResult::Imported {
        parsed,
        address_mode,
        summary,
    }
}

fn report_phase_progress(
    progress: &dyn Fn(usize, usize) -> Result<(), ()>,
    current: usize,
    total: usize,
    offset: usize,
    span: usize,
) -> Result<(), ()> {
    let phase_progress = if total == 0 {
        span
    } else {
        ((current.min(total) as u128 * span as u128) / total as u128) as usize
    };
    progress(offset + phase_progress, PROGRESS_TOTAL)
}

fn choose_address_mode(view: &BinaryView, records: &[SymbolRecord]) -> AddressMode {
    if view.image_base() == view.original_image_base() {
        return AddressMode::Direct;
    }

    let mut direct_matches = 0usize;
    let mut rebased_matches = 0usize;
    for record in records {
        direct_matches += usize::from(view.segment_at(record.address).is_some());
        if let Some(address) = rebase_address(
            record.address,
            view.original_image_base(),
            view.image_base(),
        ) {
            rebased_matches += usize::from(view.segment_at(address).is_some());
        }
    }

    if rebased_matches > direct_matches {
        AddressMode::Rebased
    } else {
        AddressMode::Direct
    }
}

fn import_symbols(
    view: &BinaryView,
    records: &[SymbolRecord],
    address_mode: AddressMode,
    progress: &dyn Fn(usize, usize) -> Result<(), ()>,
) -> ImportSummary {
    let mut summary = ImportSummary::default();
    let mut seen_addresses = HashSet::new();

    for (index, record) in records.iter().enumerate() {
        if index % 256 == 0 && progress(index, records.len()).is_err() {
            summary.cancelled = true;
            break;
        }

        let Some(address) = translate_address(view, record.address, address_mode) else {
            summary.outside_view += 1;
            continue;
        };
        if !seen_addresses.insert(address) {
            summary.duplicates += 1;
            continue;
        }
        if view.segment_at(address).is_none() {
            summary.outside_view += 1;
            continue;
        }

        let kind = match record.kind {
            SymbolKind::Function => SymbolKind::Function,
            SymbolKind::Data => SymbolKind::Data,
            SymbolKind::Infer => {
                if record.is_discovered_function() || view.offset_has_code_semantics(address) {
                    SymbolKind::Function
                } else {
                    SymbolKind::Data
                }
            }
        };

        match kind {
            SymbolKind::Function => {
                if record.is_discovered_function() {
                    // This name communicates a function boundary, not a meaningful label.
                    if view.functions_at(address).is_empty() {
                        if view.add_user_function(address).is_some() {
                            summary.created_functions += 1;
                        } else {
                            summary.failed_functions += 1;
                        }
                    } else {
                        summary.existing_functions += 1;
                    }
                } else {
                    if view.functions_at(address).is_empty() {
                        let _ = view.add_user_function(address);
                    }
                    define_symbol(view, SymbolType::Function, &record.name, address);
                    summary.named_functions += 1;
                }
            }
            SymbolKind::Data => {
                define_symbol(view, SymbolType::Data, &record.name, address);
                summary.data += 1;
            }
            SymbolKind::Infer => unreachable!("inferred above"),
        }
    }

    if !summary.cancelled {
        let _ = progress(records.len(), records.len());
    }
    summary
}

fn define_symbol(view: &BinaryView, symbol_type: SymbolType, name: &str, address: u64) {
    let symbol = SymbolBuilder::new(symbol_type, name, address).create();
    view.define_user_symbol(&symbol);
}

fn translate_address(view: &BinaryView, address: u64, mode: AddressMode) -> Option<u64> {
    match mode {
        AddressMode::Direct => Some(address),
        AddressMode::Rebased => {
            rebase_address(address, view.original_image_base(), view.image_base())
        }
    }
}

fn rebase_address(address: u64, original_base: u64, image_base: u64) -> Option<u64> {
    if image_base >= original_base {
        address.checked_add(image_base - original_base)
    } else {
        address.checked_sub(original_base - image_base)
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

fn is_supported_architecture(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("arm") || name.starts_with("thumb") || name.starts_with("aarch64")
}

fn view_logger(view: &BinaryView) -> binaryninja::rc::Ref<Logger> {
    Logger::new_with_session(LOG_NAME, view.file().session_id())
}

fn report_error(view: &BinaryView, message: &str) {
    view_logger(view).log(BnLogLevel::ErrorLog, message);
    show_message_box(
        LOG_NAME,
        message,
        MessageBoxButtonSet::OKButtonSet,
        MessageBoxIcon::ErrorIcon,
    );
}

fn report_cancelled(view: &BinaryView, message: &str) {
    view_logger(view).log(BnLogLevel::InfoLog, message);
    show_message_box(
        LOG_NAME,
        message,
        MessageBoxButtonSet::OKButtonSet,
        MessageBoxIcon::InformationIcon,
    );
}

#[allow(non_snake_case)]
#[no_mangle]
pub extern "C" fn UIPluginInit() -> bool {
    register_command(
        COMMAND_NAME,
        "Import symbols and discovered function starts from a DISARM companion file",
        ImportCompanionCommand,
    );
    bn_log(LOG_NAME, BnLogLevel::InfoLog, "Plugin loaded");
    true
}

#[cfg(test)]
mod tests {
    use binaryninja::{binary_view::BinaryViewExt, headless::Session};

    use super::{
        import_symbols, is_supported_architecture, parse_symbol_file, rebase_address, AddressMode,
    };

    #[test]
    fn recognizes_arm_architecture_names() {
        for name in ["armv7", "thumb2", "aarch64", "arm64"] {
            assert!(is_supported_architecture(name), "{name}");
        }
    }

    #[test]
    fn rejects_unrelated_architecture_names() {
        for name in ["x86", "x86_64", "mipsel", "riscv64"] {
            assert!(!is_supported_architecture(name), "{name}");
        }
    }

    #[test]
    fn translates_companion_addresses_for_rebased_views() {
        assert_eq!(rebase_address(0x1200, 0x1000, 0x5000), Some(0x5200));
        assert_eq!(rebase_address(0x5200, 0x5000, 0x1000), Some(0x1200));
        assert_eq!(rebase_address(0x100, 0x5000, 0x1000), None);
    }

    #[test]
    #[ignore = "requires an activated Binary Ninja headless license"]
    fn imports_a_companion_record_into_a_binary_ninja_view() {
        let _session = Session::new().expect("Binary Ninja headless initialization failed");
        let executable = std::env::current_exe().expect("test executable path is unavailable");
        let view =
            binaryninja::load(executable).expect("Binary Ninja could not load the test binary");
        let address = view
            .entry_point_function()
            .expect("test binary has no entry point function")
            .start();
        let expected_name = "disarm_companion_integration_test";
        let parsed = parse_symbol_file(&format!("{address:#x}|{expected_name}\n"));

        let summary = import_symbols(&view, &parsed.symbols, AddressMode::Direct, &|_, _| Ok(()));

        assert_eq!(summary.named_functions, 1);
        let symbol = view
            .symbol_by_address(address)
            .expect("the imported symbol was not defined");
        assert_eq!(symbol.raw_name().to_bytes(), expected_name.as_bytes());
    }
}
