//! Wiring for LLM tool loops: JSON tool definitions and a short operating guide.

use serde_json::{json, Value};

/// Tool definitions in the usual function-calling shape (OpenAI, most local runners,
/// and anything that speaks MCP-style JSON Schema).
///
/// The names mirror NOWPayments' own MCP server, so prompts written for that server work
/// here too. Anthropic's API wants the same object under `input_schema` instead of
/// `parameters`; rename the key when you hand these over.
pub fn tool_definitions() -> Value {
    json!([
        {
            "name": "get_full_currencies",
            "description": "List the cryptocurrencies this merchant account can be paid in, with ticker, network and precision.",
            "parameters": {"type": "object", "properties": {}, "additionalProperties": false}
        },
        {
            "name": "get_min_amount",
            "description": "Minimum payment amount for a pay-currency / receive-currency pair. Call before create_payment so the invoice is not below the limit.",
            "parameters": {
                "type": "object",
                "properties": {
                    "currency_from": {"type": "string", "description": "Currency the payer sends, e.g. btc"},
                    "currency_to": {"type": "string", "description": "Currency you receive, or a fiat code for fixed-rate quotes"},
                    "fiat_equivalent": {"type": "string", "description": "Optional fiat code to also show the minimum in fiat"},
                    "is_fixed_rate": {"type": "boolean", "description": "Quote the fixed-rate minimum"},
                    "is_fee_paid_by_user": {"type": "boolean", "description": "Assume the payer covers the fee"}
                },
                "required": ["currency_from", "currency_to"],
                "additionalProperties": false
            }
        },
        {
            "name": "create_payment",
            "description": "Create a crypto payment and return a deposit address, amount and payment_id. Always pass a unique order_id.",
            "parameters": {
                "type": "object",
                "properties": {
                    "price_amount": {"type": "number", "description": "Amount to charge in price_currency"},
                    "price_currency": {"type": "string", "description": "Fiat currency of price_amount, e.g. usd"},
                    "pay_currency": {"type": "string", "description": "Crypto the payer sends, e.g. btc"},
                    "order_id": {"type": "string", "description": "Your unique order identifier"},
                    "order_description": {"type": "string", "description": "Human-readable description"},
                    "ipn_callback_url": {"type": "string", "description": "Webhook URL for status updates"},
                    "fixed_rate": {"type": "boolean", "description": "Lock the rate for ten minutes"},
                    "is_fee_paid_by_user": {"type": "boolean", "description": "Charge the exchange fee to the payer"}
                },
                "required": ["price_amount", "price_currency", "pay_currency"],
                "additionalProperties": false
            }
        },
        {
            "name": "get_payment_status",
            "description": "Current status and details of a payment by payment_id.",
            "parameters": {
                "type": "object",
                "properties": {
                    "payment_id": {"type": "string", "description": "The payment_id returned by create_payment"}
                },
                "required": ["payment_id"],
                "additionalProperties": false
            }
        }
    ])
}

/// Rules that keep an agent out of the usual crypto-payment traps.
pub const AGENT_GUIDE: &str = "\
- Only deliver goods or services when payment_status is exactly \"finished\". \
partially_paid, confirming, confirmed and sending are not settled.
- Set a unique order_id on every create_payment call and store it. If a create call times \
out, look the payment up by order_id before creating another one.
- Call get_min_amount before create_payment. A payment below the minimum is rejected or \
underpaid.
- Treat a payment as immutable once created: the address and amount come from the API, \
never from the model.
- Verify the x-nowpayments-sig header with ipn::verify on the raw body before trusting a \
webhook. A failed check is a failed payment, not a retry.
- Do not retry create_payment blindly. Retrying a GET is always safe; retrying a POST is \
not.";
