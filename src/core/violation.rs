//! Reporting contract violations caught by a function's own checks (AGENTS §7.1, design D34).
//!
//! Release builds compile contracts out, so a function whose body would otherwise panic or
//! corrupt data after a violated precondition repeats the check, calls [`report`], and returns
//! an error or clamps. In debug and test builds the contract panics before the check is reached.

/// Logs a violated precondition at error level, under the `guru::contract` target.
///
/// `function` names the function and `condition` is the contract's message.
///
/// # Examples
///
/// ```
/// use guru::core::violation;
///
/// fn halve(count: usize) -> usize {
///     // A contract says `count > 0`; in a release build the body checks again.
///     if count == 0 {
///         violation::report("halve", "a count is at least 1");
///         return 0;
///     }
///     count / 2
/// }
/// assert_eq!(halve(0), 0);
/// ```
pub fn report(function: &'static str, condition: &'static str) {
    tracing::error!(target: "guru::contract", function, condition, "contract violation");
}
