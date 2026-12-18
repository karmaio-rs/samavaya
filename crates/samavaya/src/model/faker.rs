//! Fake data for factories: names, email addresses, text, numbers, times and identifiers.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt::Display;
use std::marker::PhantomData;
use std::ops::{Bound, RangeBounds};

use fake::Fake;
use fake::faker::address::en::{BuildingNumber, CityName, CountryCode, CountryName, PostCode, StateName, StreetName};
use fake::faker::company::en::CompanyName;
use fake::faker::internet::en::Username;
use fake::faker::lorem::en::{Paragraph, Sentence, Word};
use fake::faker::name::en::{FirstName, LastName, Name};
use fake::rand::rngs::StdRng;
use fake::rand::{RngExt, SeedableRng};
#[cfg(feature = "jiff")]
use samavaya_db::types::jiff;

/// Domains reserved for examples (RFC 2606), so a fake address can't receive mail.
const EXAMPLE_DOMAINS: [&str; 3] = ["example.com", "example.org", "example.net"];
const ALPHANUMERICS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
/// How many repeats `unique()` draws again before it appends a number.
const REDRAWS: usize = 10;

/// The random generator and the values `unique()` has handed out, one per thread.
struct State {
    rng: StdRng,
    unique: HashMap<&'static str, HashSet<String>>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State {
        rng: StdRng::seed_from_u64(entropy()),
        unique: HashMap::new(),
    });
}

/// A seed from the operating system, or from the clock and thread if it has none to give.
fn entropy() -> u64 {
    use std::hash::{BuildHasher, Hash, Hasher};

    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    std::time::SystemTime::now().hash(&mut hasher);
    std::thread::current().id().hash(&mut hasher);
    hasher.finish()
}

fn with_rng<T>(draw: impl FnOnce(&mut StdRng) -> T) -> T {
    STATE.with_borrow_mut(|state| draw(&mut state.rng))
}

/// A generator of random fake data, which a factory's definition, states and sequences receive.
///
/// ```no_run
/// # use samavaya::model::{CreateBuilder, Faker, create, factory, model};
/// # #[model] pub struct User { pub id: i64, pub name: String, pub email: String, pub bio: Option<String> }
/// #[factory(User)]
/// pub struct UserFactory;
///
/// impl UserFactory {
///     fn definition(fake: &mut Faker) -> CreateBuilder<User> {
///         create!(User {
///             name: fake.name(),
///             email: fake.unique().email(),
///             bio: fake.boolean(50).then(|| fake.paragraph()),
///         })
///     }
/// }
/// ```
///
/// Each thread has a generator of its own, seeded at random; [`Faker::seed`] seeds the current
/// thread's, so a test or seeder gets the same values on every run. [`unique`](Self::unique)
/// remembers the values it handed out on the thread.
pub struct Faker {
    /// The generator is the thread's.
    _thread: PhantomData<*const ()>,
}

impl Faker {
    /// A generator of fake values, drawing from the current thread's random state.
    pub fn new() -> Self {
        Self { _thread: PhantomData }
    }

    /// Seeds the current thread's generator, and forgets the values `unique()` handed out, so the
    /// values that follow repeat on every run.
    pub fn seed(seed: u64) {
        STATE.with_borrow_mut(|state| {
            state.rng = StdRng::seed_from_u64(seed);
            state.unique.clear();
        });
    }

    /// Values that don't repeat on this thread: `fake.unique().email()`.
    ///
    /// After a value repeats several times in a row, the string methods append a number, such as
    /// `ayla.hirthe.2@example.net`, so they never run out. [`Unique::number`] and
    /// [`Unique::alphanumeric`] can't, and panic once their range is nearly used up. Only values
    /// generated on this thread count, not rows already in the database.
    pub fn unique(&mut self) -> Unique<'_> {
        Unique { faker: self }
    }

    /// A person's full name.
    pub fn name(&mut self) -> String {
        with_rng(|rng| Name().fake_with_rng(rng))
    }

    /// A person's first name.
    pub fn first_name(&mut self) -> String {
        with_rng(|rng| FirstName().fake_with_rng(rng))
    }

    /// A person's last name.
    pub fn last_name(&mut self) -> String {
        with_rng(|rng| LastName().fake_with_rng(rng))
    }

    /// A user name, such as `ayla_hirthe`.
    pub fn user_name(&mut self) -> String {
        with_rng(|rng| Username().fake_with_rng(rng))
    }

    /// An email address at `example.com`, `example.org` or `example.net`, which can't receive mail.
    pub fn email(&mut self) -> String {
        let first = self
            .first_name()
            .to_lowercase()
            .replace(|c: char| !c.is_ascii_alphanumeric(), "");
        let last = self
            .last_name()
            .to_lowercase()
            .replace(|c: char| !c.is_ascii_alphanumeric(), "");
        let domain = self.pick(&EXAMPLE_DOMAINS);
        format!("{first}.{last}@{domain}")
    }

    /// A lorem ipsum word.
    pub fn word(&mut self) -> String {
        with_rng(|rng| Word().fake_with_rng(rng))
    }

    /// `count` lorem ipsum words, separated by spaces.
    pub fn words(&mut self, count: usize) -> String {
        (0..count).map(|_| self.word()).collect::<Vec<_>>().join(" ")
    }

    /// Three lorem ipsum words joined by hyphens, such as `aut-quia-rerum`.
    pub fn slug(&mut self) -> String {
        format!("{}-{}-{}", self.word(), self.word(), self.word())
    }

    /// A lorem ipsum sentence.
    pub fn sentence(&mut self) -> String {
        with_rng(|rng| Sentence(4..10).fake_with_rng(rng))
    }

    /// A lorem ipsum paragraph.
    pub fn paragraph(&mut self) -> String {
        with_rng(|rng| Paragraph(3..6).fake_with_rng(rng))
    }

    /// `count` lorem ipsum paragraphs, separated by blank lines.
    pub fn paragraphs(&mut self, count: usize) -> String {
        (0..count).map(|_| self.paragraph()).collect::<Vec<_>>().join("\n\n")
    }

    /// An integer in `range`, such as `fake.number(1..=100)`.
    ///
    /// # Panics
    ///
    /// If `range` is empty.
    pub fn number<T: FakeInteger>(&mut self, range: impl RangeBounds<T>) -> T {
        let (low, high) = T::bounds(&range);
        assert!(low <= high, "`number` needs a range that isn't empty");
        T::from_i128(with_rng(|rng| rng.random_range(low..=high)))
    }

    /// A number in `range` with `scale` digits after the point, such as `fake.decimal(1..=999, 2)`.
    ///
    /// # Panics
    ///
    /// If `range` is empty.
    #[cfg(feature = "rust_decimal")]
    #[cfg_attr(docsrs, doc(cfg(feature = "rust_decimal")))]
    pub fn decimal(&mut self, range: impl RangeBounds<i64>, scale: u32) -> samavaya_db::types::Decimal {
        let (low, high) = i64::bounds(&range);
        assert!(low <= high, "`decimal` needs a range that isn't empty");
        let factor = 10_i128.pow(scale);
        let units = with_rng(|rng| rng.random_range(low * factor..=high * factor));
        samavaya_db::types::Decimal::from_i128_with_scale(units, scale)
    }

    /// A float in `range`, such as `fake.float(0.0..=5.0)`.
    ///
    /// # Panics
    ///
    /// If `range` is empty or unbounded.
    pub fn float(&mut self, range: impl RangeBounds<f64>) -> f64 {
        let low = match range.start_bound() {
            Bound::Included(low) | Bound::Excluded(low) => *low,
            Bound::Unbounded => panic!("`float` needs a range with a start"),
        };
        let high = match range.end_bound() {
            Bound::Included(high) | Bound::Excluded(high) => *high,
            Bound::Unbounded => panic!("`float` needs a range with an end"),
        };
        assert!(low <= high, "`float` needs a range that isn't empty");
        if low == high {
            return low;
        }
        with_rng(|rng| rng.random_range(low..high))
    }

    /// `true` `percent`% of the time: `fake.boolean(25)`.
    pub fn boolean(&mut self, percent: u8) -> bool {
        with_rng(|rng| rng.random_range(0..100) < u32::from(percent.min(100)))
    }

    /// One of `items`, such as `fake.pick(&["draft", "review", "live"])`.
    ///
    /// # Panics
    ///
    /// If `items` is empty.
    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        assert!(!items.is_empty(), "`pick` needs at least one item");
        &items[with_rng(|rng| rng.random_range(0..items.len()))]
    }

    /// The index of one of `len` items. Not public API.
    pub(crate) fn index(&mut self, len: usize) -> usize {
        with_rng(|rng| rng.random_range(0..len))
    }

    /// A company's name.
    pub fn company(&mut self) -> String {
        with_rng(|rng| CompanyName().fake_with_rng(rng))
    }

    /// A street address, such as `4821 Kuhn Crossing`.
    pub fn street_address(&mut self) -> String {
        with_rng(|rng| {
            let number: String = BuildingNumber().fake_with_rng(rng);
            let street: String = StreetName().fake_with_rng(rng);
            format!("{number} {street}")
        })
    }

    /// A city's name.
    pub fn city(&mut self) -> String {
        with_rng(|rng| CityName().fake_with_rng(rng))
    }

    /// A state's name.
    pub fn state(&mut self) -> String {
        with_rng(|rng| StateName().fake_with_rng(rng))
    }

    /// A postal code.
    pub fn postal_code(&mut self) -> String {
        with_rng(|rng| PostCode().fake_with_rng(rng))
    }

    /// A country's name.
    pub fn country(&mut self) -> String {
        with_rng(|rng| CountryName().fake_with_rng(rng))
    }

    /// A two-letter country code.
    pub fn country_code(&mut self) -> String {
        with_rng(|rng| CountryCode().fake_with_rng(rng))
    }

    /// A phone number in the range reserved for fiction, such as `(555) 555-0142`.
    pub fn phone_number(&mut self) -> String {
        format!("({}) 555-01{:02}", self.number(201_u16..=980), self.number(0_u8..=99))
    }

    /// An `https` URL at a domain reserved for examples.
    pub fn url(&mut self) -> String {
        let word = self.word();
        format!("https://{word}.{}", self.pick(&EXAMPLE_DOMAINS))
    }

    /// An IPv4 address in the ranges reserved for documentation (RFC 5737).
    pub fn ipv4(&mut self) -> String {
        let network = self.pick(&["192.0.2", "198.51.100", "203.0.113"]);
        format!("{network}.{}", self.number(1_u8..=254))
    }

    /// An IPv6 address in the range reserved for documentation (RFC 3849).
    pub fn ipv6(&mut self) -> String {
        let groups: Vec<String> = (0..6).map(|_| format!("{:x}", self.number(0_u16..=u16::MAX))).collect();
        format!("2001:db8:{}", groups.join(":"))
    }

    /// `length` random letters and digits.
    pub fn alphanumeric(&mut self, length: usize) -> String {
        with_rng(|rng| {
            (0..length)
                .map(|_| char::from(ALPHANUMERICS[rng.random_range(0..ALPHANUMERICS.len())]))
                .collect()
        })
    }

    /// A random (version 4) UUID.
    #[cfg(feature = "uuid")]
    #[cfg_attr(docsrs, doc(cfg(feature = "uuid")))]
    pub fn uuid(&mut self) -> uuid::Uuid {
        let bytes: [u8; 16] = with_rng(|rng| rng.random());
        uuid::Builder::from_random_bytes(bytes).into_uuid()
    }

    /// A password hash of `password`, hashed once per thread and password, so a thousand fake
    /// users cost one hash: `password: fake.password("password")`.
    #[cfg(feature = "hash")]
    #[cfg_attr(docsrs, doc(cfg(feature = "hash")))]
    pub fn password(&mut self, password: &str) -> crate::hash::PasswordHash {
        thread_local! {
            static HASHES: RefCell<HashMap<String, crate::hash::PasswordHash>> = RefCell::default();
        }
        if let Some(hash) = HASHES.with_borrow(|hashes| hashes.get(password).cloned()) {
            return hash;
        }
        let hash = crate::hash::make_blocking(password).expect("hashing a password");
        HASHES.with_borrow_mut(|hashes| hashes.insert(password.to_owned(), hash.clone()));
        hash
    }
}

#[cfg(feature = "jiff")]
#[cfg_attr(docsrs, doc(cfg(feature = "jiff")))]
impl Faker {
    /// A time up to `span` ago, such as `fake.past(30.days())`.
    pub fn past(&mut self, span: jiff::Span) -> jiff::Timestamp {
        let now = jiff::Timestamp::now();
        self.between(shift(now, span.negate()), now)
    }

    /// A time up to `span` from now, such as `fake.future(1.week())`.
    pub fn future(&mut self, span: jiff::Span) -> jiff::Timestamp {
        let now = jiff::Timestamp::now();
        self.between(now, shift(now, span))
    }

    /// A time between `start` and `end`.
    ///
    /// # Panics
    ///
    /// If `end` is before `start`.
    pub fn between(&mut self, start: jiff::Timestamp, end: jiff::Timestamp) -> jiff::Timestamp {
        let (start, end) = (start.as_microsecond(), end.as_microsecond());
        assert!(start <= end, "`between` needs an end after its start");
        jiff::Timestamp::from_microsecond(with_rng(|rng| rng.random_range(start..=end))).expect("in range")
    }

    /// A date up to `span` before today in UTC, such as `fake.past_date(30.days())`.
    pub fn past_date(&mut self, span: jiff::Span) -> jiff::civil::Date {
        let today = jiff::tz::Offset::UTC.to_datetime(jiff::Timestamp::now()).date();
        self.date_between(today.checked_sub(span).expect("a date in range"), today)
    }

    /// A date up to `span` after today in UTC, such as `fake.future_date(1.year())`.
    pub fn future_date(&mut self, span: jiff::Span) -> jiff::civil::Date {
        let today = jiff::tz::Offset::UTC.to_datetime(jiff::Timestamp::now()).date();
        self.date_between(today, today.checked_add(span).expect("a date in range"))
    }

    /// A date between `start` and `end`.
    ///
    /// # Panics
    ///
    /// If `end` is before `start`.
    pub fn date_between(&mut self, start: jiff::civil::Date, end: jiff::civil::Date) -> jiff::civil::Date {
        assert!(start <= end, "`date_between` needs an end after its start");
        let days = i64::from(start.until(end).expect("dates in range").get_days());
        start
            .checked_add(jiff::Span::new().days(with_rng(|rng| rng.random_range(0..=days))))
            .expect("in range")
    }
}

/// `time` moved by `span`, which may hold calendar units, in UTC.
#[cfg(feature = "jiff")]
fn shift(time: jiff::Timestamp, span: jiff::Span) -> jiff::Timestamp {
    let utc = jiff::tz::Offset::UTC;
    let shifted = utc.to_datetime(time).checked_add(span).expect("a time in range");
    utc.to_timestamp(shifted).expect("a time in range")
}

impl Default for Faker {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Faker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Faker").finish_non_exhaustive()
    }
}

/// An integer type [`Faker::number`] draws.
pub trait FakeInteger: Copy + PartialOrd + Display + 'static {
    #[doc(hidden)]
    fn bounds(range: &impl RangeBounds<Self>) -> (i128, i128);

    #[doc(hidden)]
    fn from_i128(value: i128) -> Self;
}

macro_rules! fake_integers {
    ($($ty:ty),*) => {$(
        impl FakeInteger for $ty {
            fn bounds(range: &impl RangeBounds<Self>) -> (i128, i128) {
                let low = match range.start_bound() {
                    Bound::Included(low) => i128::from(*low),
                    Bound::Excluded(low) => i128::from(*low) + 1,
                    Bound::Unbounded => i128::from(<$ty>::MIN),
                };
                let high = match range.end_bound() {
                    Bound::Included(high) => i128::from(*high),
                    Bound::Excluded(high) => i128::from(*high) - 1,
                    Bound::Unbounded => i128::from(<$ty>::MAX),
                };
                (low, high)
            }

            fn from_i128(value: i128) -> Self {
                <$ty>::try_from(value).expect("drawn within the type's range")
            }
        }
    )*};
}

fake_integers!(i8, i16, i32, i64, u8, u16, u32, u64);

/// Fake values that don't repeat on the current thread, from [`Faker::unique`].
pub struct Unique<'a> {
    faker: &'a mut Faker,
}

impl Unique<'_> {
    /// Draws with `draw` until it gives a value not handed out before under `method`; after
    /// several repeats, `suffix` makes one unique by appending a number.
    fn claim(
        &mut self,
        method: &'static str,
        mut draw: impl FnMut(&mut Faker) -> String,
        suffix: fn(&str, usize) -> String,
    ) -> String {
        let fresh =
            |value: &str| STATE.with_borrow(|state| !state.unique.get(method).is_some_and(|seen| seen.contains(value)));
        let mut value = draw(self.faker);
        for _ in 0..REDRAWS {
            if fresh(&value) {
                break;
            }
            value = draw(self.faker);
        }
        let base = value.clone();
        let mut n = 2;
        while !fresh(&value) {
            value = suffix(&base, n);
            n += 1;
        }
        STATE.with_borrow_mut(|state| state.unique.entry(method).or_default().insert(value.clone()));
        value
    }

    fn claim_strict<T: Display>(&mut self, method: &'static str, mut draw: impl FnMut(&mut Faker) -> T) -> T {
        for _ in 0..REDRAWS * 100 {
            let value = draw(self.faker);
            let key = value.to_string();
            let claimed = STATE.with_borrow_mut(|state| state.unique.entry(method).or_default().insert(key));
            if claimed {
                return value;
            }
        }
        panic!("`unique().{method}` ran out of values that haven't been used on this thread");
    }

    /// A person's full name, unique on this thread.
    pub fn name(&mut self) -> String {
        self.claim("name", Faker::name, numbered)
    }

    /// A user name, unique on this thread.
    pub fn user_name(&mut self) -> String {
        self.claim("user_name", Faker::user_name, |base, n| format!("{base}{n}"))
    }

    /// An email address, unique on this thread.
    pub fn email(&mut self) -> String {
        self.claim("email", Faker::email, |base, n| match base.split_once('@') {
            Some((local, domain)) => format!("{local}.{n}@{domain}"),
            None => format!("{base}.{n}"),
        })
    }

    /// A lorem ipsum word, unique on this thread.
    pub fn word(&mut self) -> String {
        self.claim("word", Faker::word, |base, n| format!("{base}{n}"))
    }

    /// A slug, unique on this thread.
    pub fn slug(&mut self) -> String {
        self.claim("slug", Faker::slug, |base, n| format!("{base}-{n}"))
    }

    /// A company's name, unique on this thread.
    pub fn company(&mut self) -> String {
        self.claim("company", Faker::company, numbered)
    }

    /// A URL, unique on this thread.
    pub fn url(&mut self) -> String {
        self.claim("url", Faker::url, |base, n| format!("{base}/{n}"))
    }

    /// A phone number, unique on this thread.
    ///
    /// # Panics
    ///
    /// Once nearly all of them are used.
    pub fn phone_number(&mut self) -> String {
        self.claim_strict("phone_number", Faker::phone_number)
    }

    /// An integer in `range`, unique on this thread.
    ///
    /// # Panics
    ///
    /// Once nearly all of `range` is used.
    pub fn number<T: FakeInteger>(&mut self, range: impl RangeBounds<T> + Clone) -> T {
        self.claim_strict("number", |faker| faker.number(range.clone()))
    }

    /// `length` random letters and digits, unique on this thread.
    ///
    /// # Panics
    ///
    /// Once nearly all of them are used.
    pub fn alphanumeric(&mut self, length: usize) -> String {
        self.claim_strict("alphanumeric", |faker| faker.alphanumeric(length))
    }
}

fn numbered(base: &str, n: usize) -> String {
    format!("{base} {n}")
}

impl std::fmt::Debug for Unique<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Unique").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_seed_repeats_the_values() {
        let mut fake = Faker::new();
        Faker::seed(7);
        let first = (fake.name(), fake.email(), fake.number(1..=1000_i64));
        Faker::seed(7);
        assert_eq!(first, (fake.name(), fake.email(), fake.number(1..=1000_i64)));
    }

    #[test]
    fn unique_values_dont_repeat() {
        let mut fake = Faker::new();
        Faker::seed(1);
        let words: HashSet<String> = (0..500).map(|_| fake.unique().word()).collect();
        assert_eq!(words.len(), 500);
        let numbers: HashSet<u8> = (0..10).map(|_| fake.unique().number(1_u8..=10)).collect();
        assert_eq!(numbers.len(), 10);
    }

    #[test]
    #[should_panic(expected = "ran out of values")]
    fn unique_numbers_run_out() {
        let mut fake = Faker::new();
        Faker::seed(2);
        for _ in 0..3 {
            fake.unique().number(1_u8..=2);
        }
    }

    #[cfg(feature = "jiff")]
    #[test]
    fn times_stay_in_range() {
        use jiff::ToSpan;

        let mut fake = Faker::new();
        let now = jiff::Timestamp::now();
        for _ in 0..100 {
            let past = fake.past(30.days());
            assert!(past <= jiff::Timestamp::now() && past >= now - 721.hours());
            assert!(fake.future(1.hour()) >= now);
            let (start, end) = (jiff::civil::date(2024, 1, 1), jiff::civil::date(2024, 1, 3));
            assert!((start..=end).contains(&fake.date_between(start, end)));
            assert!(fake.past_date(1.week()) <= fake.future_date(1.week()));
        }
    }

    #[test]
    fn values_stay_in_range() {
        let mut fake = Faker::new();
        for _ in 0..1000 {
            assert!((5..=9).contains(&fake.number(5..=9_i32)));
            assert!((0.0..=1.0).contains(&fake.float(0.0..=1.0)));
            assert!(fake.email().contains("@example."));
        }
        assert!(!fake.boolean(0));
        assert!(fake.boolean(100));
        assert_eq!(fake.alphanumeric(12).len(), 12);
        let ipv4 = fake.ipv4();
        assert!(
            ["192.0.2.", "198.51.100.", "203.0.113."]
                .iter()
                .any(|net| ipv4.starts_with(net)),
            "{ipv4}"
        );
        assert!(fake.ipv6().starts_with("2001:db8:"));
    }
}
