//! Serial-verification harness: replays the Dec 5, 2026 harness cases
//! against the Rust verifier. Case file format (TSV):
//!   case_name \t serial \t machine_id \t now_epoch
//! Output is per-case outcome ONLY — serials, keys, and fingerprints
//! are never printed.
//!
//! Usage:
//!   pulse-license-harness <cases.tsv>
//!   pulse-license-harness keychain-test
#[cfg(target_os = "macos")]
use pulse_licensing::{keychain, machine_id, Verifier};

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("pulse-license-harness keychain-file test is macOS-only.");
}

#[cfg(target_os = "macos")]
fn main() {
    let arg = std::env::args().nth(1).unwrap_or_default();
    if arg == "keychain-test" {
        keychain_test();
        return;
    }
    if arg == "open-load" {
        // debug: open an existing keychain file and load an item from it
        let a: Vec<String> = std::env::args().skip(2).collect();
        let kc = keychain::open_keychain(&a[0], &a[1]).expect("open failed");
        let saved = keychain::current_search_list();
        let _ = keychain::set_search_list(&[kc.handle]);
        match keychain::load(&a[2], &a[3]) {
            Some(v) => println!("open-load -> found {} bytes", v.len()),
            None => println!("open-load -> not found"),
        }
        if let Some(list) = saved {
            let _ = keychain::restore_search_list(list);
        }
        return;
    }
    if arg == "open-store" {
        // debug: open an existing keychain file and store an item in it
        let a: Vec<String> = std::env::args().skip(2).collect();
        let kc = keychain::open_keychain(&a[0], &a[1]).expect("open failed");
        match keychain::store_in(&a[2], &a[3], a[4].as_bytes(), Some(kc.handle)) {
            Ok(()) => println!("open-store -> ok"),
            Err(s) => println!("open-store -> FAILED status={s}"),
        }
        return;
    }
    let text = std::fs::read_to_string(&arg).unwrap_or_else(|e| {
        eprintln!("cannot read cases file: {e}");
        std::process::exit(2);
    });
    let verifier = Verifier::production();
    let mut pass = 0;
    let mut total = 0;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != 4 {
            println!("{} -> HARNESS-ERROR (bad line)", fields.first().unwrap_or(&"?"));
            continue;
        }
        let (name, serial, machine, now_s) = (fields[0], fields[1], fields[2], fields[3]);
        let now: u64 = now_s.trim().parse().unwrap_or(0);
        let outcome = match verifier.verify(serial, machine, now) {
            Ok(_) => "valid".to_string(),
            Err(e) => e.as_str().to_string(),
        };
        let expected = expected_for(name);
        let ok = outcome == expected;
        total += 1;
        if ok {
            pass += 1;
        }
        println!("{name} -> {outcome} (expected {expected}) {}", if ok { "PASS" } else { "FAIL" });
        // For the bound-genuine case, additionally prove the local
        // machine identity derivation matches the machine the serial
        // was bound to — boolean only, the value is never printed.
        if name == "genuine_bound_own_machine" {
            let mine = machine_id();
            let matches = !mine.is_empty() && mine.to_uppercase() == machine.to_uppercase();
            total += 1;
            if matches {
                pass += 1;
            }
            println!(
                "machine_identity_derivation -> {} {}",
                if matches { "matches bound machine" } else { "MISMATCH" },
                if matches { "PASS" } else { "FAIL" }
            );
        }
    }
    println!("harness: {pass}/{total}");
}

#[cfg(target_os = "macos")]
fn expected_for(case: &str) -> &'static str {
    match case {
        // Dec 9, 2026 (emailed-code model): machine binding is no
        // longer enforced, so a bound serial verifies on any machine
        // — "bound_wrong_machine" expects valid, not wrongMachine.
        "genuine_unbound" | "genuine_bound_own_machine" | "bound_wrong_machine"
        | "oneday_in_window" => "valid",
        "wrong_key" | "tampered" => "badSignature",
        "legacy_checksum" | "garbage" => "malformed",
        "oneday_expired" => "expired",
        _ => "?",
    }
}

#[cfg(target_os = "macos")]
fn keychain_test() {
    const SERVICE: &str = "com.metaphasicgroup.pulseai.rust-test";
    const ACCOUNT: &str = "phase2-keychain-test";

    // First record what the DEFAULT keychain does in this session —
    // over SSH it refuses with errSecInteractionNotAllowed; the shipped
    // app runs in a GUI session where it works. Report honestly either
    // way, then prove the SecItem round-trip against a dedicated
    // keychain file (identical calls, kSecUseKeychain target).
    let _ = keychain::delete(SERVICE, ACCOUNT);
    match keychain::store(SERVICE, ACCOUNT, b"default-keychain-probe") {
        Ok(()) => {
            println!("default keychain store -> ok (session has keychain access)");
            let _ = keychain::delete(SERVICE, ACCOUNT);
        }
        Err(status) => {
            println!("default keychain store -> refused status={status} (headless session; expected over SSH)");
        }
    }

    let home = std::env::var("HOME").unwrap_or_default();
    let kc_path = format!(
        "{home}/Library/Keychains/pulse-rust-test-{}.keychain-db",
        std::process::id()
    );
    let kc = match keychain::create_keychain(&kc_path, "pulse-rust-test-pw") {
        Ok(kc) => {
            println!("test keychain created -> ok");
            kc
        }
        Err(status) => {
            println!("test keychain create -> FAILED status={status}");
            std::process::exit(1);
        }
    };
    // Scope this process's keychain search list to the test keychain
    // so the query-type calls (load/delete) search it; adds are aimed
    // with kSecUseKeychain via store_in. The original list is restored
    // before exit on every path.
    let saved_list = keychain::current_search_list();
    if keychain::set_search_list(&[kc.handle]).is_err() {
        println!("keychain search-list scoping -> FAILED");
        let _ = keychain::delete_keychain(&kc);
        std::process::exit(1);
    }
    println!(
        "search list scoped -> ok (was {} keychain(s))",
        saved_list.map(|l| keychain::search_list_len(l)).unwrap_or(-1)
    );
    let handle = Some(kc.handle);
    let secret: Vec<u8> = (0u8..64).map(|i| i.wrapping_mul(7).wrapping_add(13)).collect();
    let fail = |msg: &str| -> ! {
        println!("{msg}");
        if let Some(list) = saved_list {
            let _ = keychain::restore_search_list(list);
        }
        let _ = keychain::delete_keychain(&kc);
        std::process::exit(1);
    };
    match keychain::store_in(SERVICE, ACCOUNT, &secret, handle) {
        Ok(()) => println!("keychain store -> ok"),
        Err(status) => fail(&format!("keychain store -> FAILED status={status}")),
    }
    match keychain::load(SERVICE, ACCOUNT) {
        Some(back) if back == secret => println!("keychain load -> round-trip match"),
        Some(_) => fail("keychain load -> MISMATCH"),
        None => fail("keychain load -> not found"),
    }
    // Update path (add-or-update semantics)
    let secret2: Vec<u8> = vec![0xAB; 16];
    match keychain::store_in(SERVICE, ACCOUNT, &secret2, handle) {
        Ok(()) => match keychain::load(SERVICE, ACCOUNT) {
            Some(back) if back == secret2 => println!("keychain update -> round-trip match"),
            _ => fail("keychain update -> MISMATCH"),
        },
        Err(status) => fail(&format!("keychain update -> FAILED status={status}")),
    }
    match keychain::delete(SERVICE, ACCOUNT) {
        Ok(()) => println!("keychain delete -> ok"),
        Err(status) => fail(&format!("keychain delete -> FAILED status={status}")),
    }
    match keychain::load(SERVICE, ACCOUNT) {
        None => println!("keychain post-delete load -> absent (as expected)"),
        Some(_) => fail("keychain post-delete load -> STILL PRESENT"),
    }
    if let Some(list) = saved_list {
        let _ = keychain::restore_search_list(list);
    }
    match keychain::delete_keychain(&kc) {
        Ok(()) => println!("test keychain deleted -> ok"),
        Err(status) => {
            println!("test keychain delete -> FAILED status={status}");
            std::process::exit(1);
        }
    }
    println!("keychain-test: PASS");
}
