use kraai_persistence::CacheObservation;
use kraai_types::{TokenUsage, Usd};

const PERMILLE: u64 = 1000;

pub(crate) type PriceFn<'a> = &'a (dyn Fn(&TokenUsage) -> Option<Usd> + Send + Sync);

/// Prices a request on the assumption that the provider reuses everything the previous request
/// sent, unless its cache entries are known to have expired. Reported usage never proves caching
/// is off: a miss can follow an expired or evicted entry, and many providers report nothing.
pub(crate) struct Economics<'a> {
    pub(crate) price: Option<PriceFn<'a>>,
    pub(crate) writes: bool,
    pub(crate) tokens_permille: u64,
    pub(crate) expired: bool,
    pub(crate) output_tokens: usize,
    /// How many requests are expected to repeat what this one sends, itself included.
    pub(crate) requests: usize,
}

impl<'a> Economics<'a> {
    pub(crate) fn new(
        price: Option<PriceFn<'a>>,
        observation: Option<&CacheObservation>,
        expired: bool,
        output_tokens: usize,
        requests: usize,
    ) -> Self {
        Self {
            price,
            writes: observation.is_some_and(|observation| observation.writes),
            tokens_permille: observation
                .and_then(|observation| observation.tokens_permille)
                .map_or(PERMILLE, u64::from),
            expired,
            output_tokens,
            requests,
        }
    }

    pub(super) fn cached_tokens(&self, reusable: usize) -> usize {
        if self.expired {
            return 0;
        }
        scale(reusable, self.tokens_permille)
    }

    /// Cost in nanodollars of the expected requests, the first with `reusable` estimated tokens
    /// already cached and the rest with everything cached.
    pub(super) fn run_cost(&self, total: usize, reusable: usize) -> Option<u64> {
        let first = self.request_cost(total, reusable, self.output_tokens)?;
        let repeats = u64::try_from(self.requests.saturating_sub(1)).ok()?;
        if repeats == 0 {
            return Some(first);
        }
        let total = scale(total, self.tokens_permille);
        let repeat = self.cost(total, total, self.output_tokens)?;
        first.checked_add(repeat.checked_mul(repeats)?)
    }

    /// Cost of one request in nanodollars, with `reusable` estimated tokens already cached.
    pub(super) fn request_cost(&self, total: usize, reusable: usize, output: usize) -> Option<u64> {
        let total = scale(total, self.tokens_permille);
        self.cost(total, self.cached_tokens(reusable).min(total), output)
    }

    fn cost(&self, total: usize, cached: usize, output: usize) -> Option<u64> {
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
