mod symbol_file;

use std::{collections::HashSet, fs, sync::Mutex};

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
use symbol_file::{parse_symbol_file, SymbolKind, SymbolRecord};

const LOG_NAME: &str = "DISARM Companion";
const COMMAND_NAME: &str = "DISARM Companion\\Import Companion...";

struct ImportCompanionCommand;

impl Command for ImportCompanionCommand {
    fn action(&self, view: &BinaryView) {
        let Some(path) = get_open_filename_input("Select a DISARM companion file", "All files (*)")
        else {
            return;
        };

        let contents = match fs::read_to_string(&path) {
            Ok(contents) => contents,
            Err(error) => {
                report_error(view, &format!("Could not read {}: {error}", path.display()));
                return;
            }
        };

        let parsed = parse_symbol_file(&contents);
        if parsed.symbols.is_empty() {
            report_error(
                view,
                "No supported symbols were found. DISARM companion records must use `0xADDRESS|symbol_name`.",
            );
            return;
        }

        let address_mode = choose_address_mode(view, &parsed.symbols);
        let import_result = Mutex::new(None);
        let dialog_result = run_progress_dialog("Importing DISARM companion", true, |progress| {
            let summary = import_symbols(view, &parsed.symbols, address_mode, progress.as_ref());
            *lock_unpoisoned(&import_result) = Some(summary);
        });
        let mut summary = lock_unpoisoned(&import_result).take().unwrap_or_default();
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
