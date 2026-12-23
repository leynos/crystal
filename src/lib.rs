//! `Crystal` library support for the application crate.

/// Returns the generated application greeting.
///
/// # Examples
///
/// ```
/// use crystal::greet;
///
/// assert_eq!(greet(), "Hello from Crystal!");
/// ```
#[must_use]
pub const fn greet() -> &'static str { "Hello from Crystal!" }
