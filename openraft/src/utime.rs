use core::fmt;
use std::ops::Deref;
use std::ops::DerefMut;
use std::time::Duration;

use crate::Instant;
use crate::display_ext::DisplayInstantExt;

/// Stores an object along with its last update time and lease duration.
/// The lease duration specifies how long the object remains valid.
#[derive(Debug, Clone)]
#[derive(PartialEq, Eq)]
pub(crate) struct Leased<T, I: Instant> {
    data: T,
    last_update: Option<I>,
    lease: Duration,
    lease_enabled: bool,
}

impl<T: fmt::Display, I: Instant> fmt::Display for Leased<T, I> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let enabled = if self.lease_enabled { "enabled" } else { "disabled" };

        match self.last_update {
            Some(utime) => write!(f, "{}@{}+{:?}({})", self.data, utime.display(), self.lease, enabled),
            None => write!(f, "{}({})", self.data, enabled),
        }
    }
}

impl<T: Default, I: Instant> Default for Leased<T, I> {
    fn default() -> Self {
        Self {
            data: T::default(),
            last_update: None,
            lease: Default::default(),
            lease_enabled: true,
        }
    }
}

impl<T, I: Instant> Deref for Leased<T, I> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.data
    }
}

impl<T, I: Instant> DerefMut for Leased<T, I> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.data
    }
}

impl<T, I: Instant> Leased<T, I> {
    /// Creates a new object that keeps track of the time when it was last updated.
    pub(crate) fn new(now: I, lease: Duration, data: T) -> Self {
        Self {
            data,
            last_update: Some(now),
            lease,
            lease_enabled: true,
        }
    }

    /// Creates a new object that has no last-updated time.
    pub(crate) fn without_last_update(data: T) -> Self {
        Self {
            data,
            last_update: None,
            lease: Duration::default(),
            lease_enabled: true,
        }
    }

    /// Return the last updated time of this object.
    pub(crate) fn last_update(&self) -> Option<I> {
        self.last_update
    }

    /// Return a tuple of the last updated time, lease duration, and whether the lease is enabled.
    #[allow(dead_code)]
    pub(crate) fn lease_info(&self) -> (Option<I>, Duration, bool) {
        (self.last_update, self.lease, self.lease_enabled)
    }

    /// Return a Display instance that shows the last updated time and lease duration relative to
    /// `now`.
    pub(crate) fn display_lease_info(&self, now: I) -> impl fmt::Display + '_ {
        struct DisplayLeaseInfo<'a, T, I: Instant> {
            now: I,
            leased: &'a Leased<T, I>,
        }

        impl<T, I> fmt::Display for DisplayLeaseInfo<'_, T, I>
        where I: Instant
        {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                match &self.leased.last_update {
                    Some(utime) => {
                        let expire_at = *utime + self.leased.lease;
                        write!(
                            f,
                            "now: {}, last_update: {}({:?} ago), lease: {:?}, expire at: {}({:?} since now)",
                            self.now.display(),
                            utime.display(),
                            self.now.saturating_duration_since(*utime),
                            self.leased.lease,
                            expire_at.display(),
                            expire_at.saturating_duration_since(self.now)
                        )
                    }
                    None => {
                        write!(f, "last_update: None")
                    }
                }
            }
        }

        DisplayLeaseInfo { now, leased: self }
    }

    /// Consumes this object and returns the inner data.
    #[allow(dead_code)]
    pub(crate) fn into_inner(self) -> T {
        self.data
    }

    /// Update the content of the object and the last updated time.
    pub(crate) fn update(&mut self, now: I, lease: Duration, data: T) {
        self.data = data;
        self.last_update = Some(now);
        self.lease = lease;
        self.lease_enabled = true;
    }

    /// Set the lease duration to zero, and keep it zero until the next [`Self::update()`].
    ///
    /// The last updated time is kept, and the `timeout` passed to [`Self::expires_at()`] or
    /// [`Self::is_expired()`] is still added to it. So the object stays valid until the last
    /// updated time plus `timeout`, and with a zero `timeout` it is still valid at exactly the last
    /// updated time.
    ///
    /// While the lease is disabled, [`Self::touch()`] still advances the last updated time, and so
    /// moves that deadline, but leaves the lease duration at zero. [`Self::update()`] restores
    /// lease renewal.
    pub(crate) fn disable_lease(&mut self) {
        self.lease = Duration::default();
        self.lease_enabled = false;
    }

    /// Return the last instant at which this object is still valid, with `timeout` added to the
    /// lease.
    ///
    /// The object expires once `now` is strictly later than the returned instant. `None` means it
    /// has never been updated, and is therefore always expired.
    pub(crate) fn expires_at(&self, timeout: Duration) -> Option<I> {
        self.last_update.map(|utime| utime + self.lease + timeout)
    }

    /// Checks if the value is expired based on the provided `now` timestamp.
    /// An additional `timeout` parameter can be used to extend the lease under various situations.
    pub(crate) fn is_expired(&self, now: I, timeout: Duration) -> bool {
        match self.expires_at(timeout) {
            Some(expires_at) => now > expires_at,
            None => true,
        }
    }

    /// Set the last updated time to `now`, and the lease duration to `lease`.
    ///
    /// When [`Self::disable_lease()`] has disabled the lease, only the last updated time changes:
    /// the lease duration stays zero, and the object then expires once `now` plus the `timeout`
    /// passed to [`Self::is_expired()`] has passed.
    pub(crate) fn touch(&mut self, now: I, lease: Duration) {
        debug_assert!(
            Some(now) >= self.last_update,
            "expect now: {}, must >= self.utime: {}, {:?}",
            now.display(),
            self.last_update.unwrap().display(),
            self.last_update.unwrap() - now,
        );
        self.last_update = Some(now);
        if self.lease_enabled {
            self.lease = lease;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;
    use std::time::Instant;

    use super::Leased;

    const LEASE: Duration = Duration::from_millis(100);
    const NANO: Duration = Duration::from_nanos(1);

    #[test]
    fn test_expires_at_is_the_last_valid_instant() {
        let t0 = Instant::now();
        let leased = Leased::new(t0, LEASE, ());

        let boundary = t0 + LEASE;
        assert_eq!(Some(boundary), leased.expires_at(Duration::ZERO));

        assert!(!leased.is_expired(boundary - NANO, Duration::ZERO));
        assert!(
            !leased.is_expired(boundary, Duration::ZERO),
            "expiration is strictly after the boundary"
        );
        assert!(leased.is_expired(boundary + NANO, Duration::ZERO));
    }

    #[test]
    fn test_expires_at_adds_the_timeout() {
        let t0 = Instant::now();
        let leased = Leased::new(t0, LEASE, ());
        let timeout = Duration::from_millis(30);

        let boundary = t0 + LEASE + timeout;
        assert_eq!(Some(boundary), leased.expires_at(timeout));

        assert!(!leased.is_expired(boundary, timeout));
        assert!(leased.is_expired(boundary + NANO, timeout));
    }

    #[test]
    fn test_never_updated_has_no_boundary_and_is_expired() {
        let now = Instant::now();

        for leased in [Leased::<(), Instant>::without_last_update(()), Leased::default()] {
            assert_eq!(None, leased.expires_at(LEASE));
            assert!(leased.is_expired(now, LEASE));
        }
    }

    #[test]
    fn test_touch_moves_the_boundary() {
        let t0 = Instant::now();
        let mut leased = Leased::new(t0, LEASE, ());

        let t1 = t0 + Duration::from_millis(40);
        let longer = Duration::from_millis(200);
        leased.touch(t1, longer);

        let boundary = t1 + longer;
        assert_eq!(Some(boundary), leased.expires_at(Duration::ZERO));
        assert!(!leased.is_expired(boundary, Duration::ZERO));
        assert!(leased.is_expired(boundary + NANO, Duration::ZERO));
    }

    #[test]
    fn test_disabled_lease_leaves_only_the_timeout() {
        let t0 = Instant::now();
        let mut leased = Leased::new(t0, LEASE, ());
        leased.disable_lease();

        let timeout = Duration::from_millis(30);
        assert_eq!(Some(t0 + timeout), leased.expires_at(timeout));
        assert!(leased.is_expired(t0 + NANO, Duration::ZERO));

        let t1 = t0 + Duration::from_millis(10);
        leased.touch(t1, LEASE);
        assert_eq!(
            Some(t1),
            leased.expires_at(Duration::ZERO),
            "touch() must not restore a disabled lease"
        );

        leased.update(t1, LEASE, ());
        assert_eq!(Some(t1 + LEASE), leased.expires_at(Duration::ZERO));
    }
}
