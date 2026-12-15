use kraai_persistence::CacheObservation;
use kraai_types::{TokenUsage, Usd};

const PERMILLE: u64 = 1000;

pub(crate) type PriceFn<'a> = &'a (dyn Fn(&TokenUsage) -> Option<Usd> + Send + Sync);

/// Prices a request on the assumption that the provider reuses everything the previous request
/// sent. Reported usage never proves caching is off: a miss can follow an expired or evicted
/// entry, and many providers report nothing.
pub(crate) struct Economics<'a> {
    pub(crate) price: Option<PriceFn<'a>>,
    pub(crate) writes: bool,
    pub(crate) tokens_permille: u64,
    pub(crate) output_tokens: usize,
}

impl<'a> Economics<'a> {
    pub(crate) fn new(
        price: Option<PriceFn<'a>>,
        observation: Option<&CacheObservation>,
        output_tokens: usize,
    ) -> Self {
        Self {
            price,
            writes: observation.is_some_and(|observation| observation.writes),
            tokens_permille: observation
                .and_then(|observation| observation.tokens_permille)
                .map_or(PERMILLE, u64::from),
            output_tokens,
        }
    }

    pub(super) fn cached_tokens(&self, reusable: usize) -> usize {
        scale(reusable, self.tokens_permille)
    }

    /// Cost of one request in nanodollars, with `reusable` estimated tokens already cached.
    pub(super) fn request_cost(&self, total: usize, reusable: usize, output: usize) -> Option<u64> {
        let total = scale(total, self.tokens_permille);
        let cached = self.cached_tokens(reusable).min(total);
        let uncached = total.saturating_sub(cached);
        let (input_tokens, cache_write_tokens) = if self.writes {
            (0, uncached)
        } else {
            (uncached, 0)
        };
        let usage = TokenUsage {
            input_tokens,
            cache_write_tokens,
            cache_read_tokens: cached,
            output_tokens: output,
            ..TokenUsage::default()
        };
        (self.price?)(&usage).map(|cost| cost.0)
    }
}

fn scale(tokens: usize, permille: u64) -> usize {
    usize::try_from((tokens as u128).saturating_mul(u128::from(permille)) / u128::from(PERMILLE))
        .unwrap_or(usize::MAX)
}
