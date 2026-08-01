//! CRC32 for DualSense Bluetooth output reports.
//!
//! Every Bluetooth output report ends with a little-endian CRC32 over the
//! report, seeded with a `0xA2` prefix byte that is not itself transmitted.
//! The controller rejects a report whose CRC does not match, so this is not
//! optional and not a checksum the host can skip.
//!
//! The polynomial is the standard reflected `0xEDB88320`. The firmware uses a
//! 16-entry nibble table to keep it small on a microcontroller; here a 256-entry
//! table costs a kilobyte and halves the work, which is the right trade on a
//! host and an example of not carrying a firmware constraint across.

/// The seed byte the controller expects, prepended to the report before the
/// CRC is computed but never sent.
pub const SEED_BYTE: u8 = 0xA2;

const POLYNOMIAL: u32 = 0xEDB8_8320;

/// Reflected CRC32 table, built at compile time so there is no initialisation
/// order to reason about and no lock on first use.
static TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut index = 0;
    while index < 256 {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 != 0 {
                (value >> 1) ^ POLYNOMIAL
            } else {
                value >> 1
            };
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
};

/// Continue a CRC over more bytes.
pub fn update(mut crc: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        crc = (crc >> 8) ^ TABLE[((crc ^ byte as u32) & 0xFF) as usize];
    }
    crc
}

/// CRC32 of an output report body, seeded the way the controller expects.
pub fn compute(body: &[u8]) -> u32 {
    let crc = update(0xFFFF_FFFF, &[SEED_BYTE]);
    !update(crc, body)
}

/// Write the CRC of everything before the last four bytes into those bytes.
///
/// Takes the whole report so the caller cannot get the split wrong, which is
/// the mistake this signature exists to prevent.
pub fn seal(report: &mut [u8]) {
    debug_assert!(report.len() > 4, "report too short to hold a CRC");
    let split = report.len() - 4;
    let crc = compute(&report[..split]);
    report[split..].copy_from_slice(&crc.to_le_bytes());
}

/// Whether a complete report's trailing CRC matches its body.
pub fn verify(report: &[u8]) -> bool {
    if report.len() <= 4 {
        return false;
    }
    let split = report.len() - 4;
    let expected = u32::from_le_bytes([
        report[split],
        report[split + 1],
        report[split + 2],
        report[split + 3],
    ]);
    compute(&report[..split]) == expected
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bit-by-bit definition, kept as an independent check on the table.
    fn reference(body: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in std::iter::once(&SEED_BYTE).chain(body) {
            crc ^= byte as u32;
            for _ in 0..8 {
                let mask = if crc & 1 != 0 { POLYNOMIAL } else { 0 };
                crc = (crc >> 1) ^ mask;
            }
        }
        !crc
    }

    #[test]
    fn table_matches_the_bitwise_definition() {
        for len in 0..64usize {
            let body: Vec<u8> = (0..len).map(|index| (index * 7 + 3) as u8).collect();
            assert_eq!(compute(&body), reference(&body), "length {len}");
        }
    }

    #[test]
    fn seal_then_verify_round_trips() {
        for len in [78usize, 142, 398, 547] {
            let mut report: Vec<u8> = (0..len).map(|index| index as u8).collect();
            seal(&mut report);
            assert!(verify(&report), "length {len}");
        }
    }

    #[test]
    fn a_flipped_bit_fails_verification() {
        let mut report: Vec<u8> = (0..78).map(|index| index as u8).collect();
        seal(&mut report);
        assert!(verify(&report));
        report[10] ^= 0x01;
        assert!(!verify(&report));
    }

    #[test]
    fn the_seed_byte_matters() {
        // Without the 0xA2 seed the controller's CRC would differ, so a plain
        // CRC32 must not accidentally agree with ours.
        let body = [0u8; 16];
        let unseeded = !update(0xFFFF_FFFF, &body);
        assert_ne!(compute(&body), unseeded);
    }

    #[test]
    fn rejects_reports_too_short_to_hold_a_crc() {
        assert!(!verify(&[]));
        assert!(!verify(&[1, 2, 3, 4]));
    }
}
