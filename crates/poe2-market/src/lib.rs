#![forbid(unsafe_code)]

pub mod economy;
pub mod error;
pub mod trade2;

pub use economy::{
    CurrencyPriceEntry, EconomyClient, MarketPrices, PriceSource, default_fallback_prices,
    merge_poe_ninja_categories, parse_poe_ninja_exchange_overview,
    parse_poe2scout_currency_response,
};
pub use error::{MarketError, Result};
pub use trade2::{
    RateLimitRule, RateLimitState, RateLimiter, Trade2Client, TradeListingPreview, TradePrice,
    TradeQuery, TradeSearchPreview, TradeStatFilter, WandTradeFilter, build_browser_url,
    build_wand_trade_query, parse_rate_limit_header, parse_rate_limit_state_header,
    parse_trade2_fetch_response, parse_trade2_search_response,
};
