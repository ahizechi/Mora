//! The Donate row in Settings → General: the maintainer's Solana address, a QR code a
//! phone wallet can scan, and an Open wallet action when a desktop wallet handles `solana:` links.

use serde::Serialize;

/// The one donation address Mora shows. Solana (SOL) only.
const SOL_ADDRESS: &str = "BeDDQNYmdGYSMMBtqo1yUxJHo7PEuA674N9fmGSLF27d";

/// A Solana Pay transfer request: wallets open it as a payment to the address, asking the amount.
pub(crate) fn payment_link() -> String {
    format!("solana:{SOL_ADDRESS}?label=Mora")
}

#[derive(Serialize)]
pub(crate) struct DonationInfo {
    address: &'static str,
    /// Modules per side, without the quiet zone the panel adds around them.
    qr_width: usize,
    /// Row-major modules, `1` dark and `0` light.
    qr: String,
    /// A desktop wallet is registered for `solana:` links, so Open wallet can work.
    wallet: bool,
}

pub(crate) fn info() -> Result<DonationInfo, String> {
    let code = qrcode::QrCode::with_error_correction_level(payment_link(), qrcode::EcLevel::M)
        .map_err(|_| "Could not draw the QR code.".to_string())?;
    let qr = code
        .to_colors()
        .iter()
        .map(|c| if *c == qrcode::Color::Dark { '1' } else { '0' })
        .collect();
    Ok(DonationInfo {
        address: SOL_ADDRESS,
        qr_width: code.width(),
        qr,
        wallet: wallet_installed(),
    })
}

/// Windows lists URL protocol handlers under HKEY_CLASSES_ROOT\<scheme> with a `URL Protocol` value.
#[cfg(windows)]
fn wallet_installed() -> bool {
    winreg::RegKey::predef(winreg::enums::HKEY_CLASSES_ROOT)
        .open_subkey("solana")
        .and_then(|key| key.get_raw_value("URL Protocol"))
        .is_ok()
}

// unit: the panel draws these modules; the browser checks use a fixture, not this encoder.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_is_a_square_solana_pay_link_to_the_one_address() {
        assert_eq!(payment_link(), format!("solana:{SOL_ADDRESS}?label=Mora"));
        let info = info().unwrap();
        assert_eq!(info.address, SOL_ADDRESS);
        assert_eq!(info.qr.len(), info.qr_width * info.qr_width);
        assert!(info.qr.chars().all(|c| c == '0' || c == '1'));
        // Every QR code starts with a 7x7 finder square in its top-left corner.
        assert_eq!(&info.qr[..7], "1111111");
    }
}
