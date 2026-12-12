#![forbid(unsafe_code)]

pub mod economy;
pub mod error;
pub mod trade2;

pub use economy::{
    CurrencyPriceEntry, EconomyClient, LeagueOption, MarketPrices, PriceSource,
    PrimaryCurrencyUnit, default_fallback_leagues, default_fallback_prices,
    fallback_price_ex_for_currency, merge_poe_ninja_categories, offline_fallback_price_div,
    parse_poe_ninja_exchange_overview, parse_poe_ninja_leagues, parse_poe2scout_currency_response,
    parse_trade2_leagues,
};
pub use error::{MarketError, Result};
pub use trade2::{
    RateLimitRule, RateLimitState, RateLimiter, Trade2Client, TradeListingPreview,
    TradeLotShapeFilter, TradePrice, TradeQuery, TradeSearchPreview, TradeStatCountGroup,
    TradeStatFilter, WandTradeFilter, build_browser_url, build_item_trade_query,
    build_wand_trade_query, clean_trade2_mod_markup, count_listing_explicit_mods,
    filter_listings_by_shape, listing_matches_shape, map_explicit_mod_stats_to_trade_filters,
    map_explicit_mod_to_trade_stat, map_explicit_mod_to_trade_stats,
    map_fractured_mod_stats_to_trade_filters, map_fractured_mod_to_trade_stat,
    parse_rate_limit_header, parse_rate_limit_state_header, parse_trade2_fetch_response,
    parse_trade2_search_response, trade_price_to_exalted,
};
