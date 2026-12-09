//! Request and response types, kept close to the API's own field names.

mod amount;
mod currency;
mod flex;
mod id;
mod payment;
mod payout;
mod status;
mod validate;

pub use amount::{Estimate, EstimateRequest, MinAmount, MinAmountRequest};
pub use currency::{Currencies, CurrencyEntry, CurrencyInfo, FullCurrencies, MerchantCoins};
pub use id::Id;
pub use payment::{CreatePayment, NextAction, Payment, PaymentBrief, PaymentStatus};
pub use payout::{ValidateAddressRequest, ValidatedAddress};
pub use status::ApiStatus;

// Deserialisation helpers for the API's loose number/string typing. Crate-internal.
pub(crate) use flex::{de_f64, de_opt_bool, de_opt_f64, de_opt_string};
