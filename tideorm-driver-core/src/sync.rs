/// The pool's fair semaphore, Tokio's.
pub struct AsyncSemaphore {
    #[cfg(feature = "_rt-tokio")]
    inner: tokio::sync::Semaphore,
}

impl AsyncSemaphore {
    #[track_caller]
    pub fn new(permits: usize) -> Self {
        #[cfg(feature = "_rt-tokio")]
        return AsyncSemaphore {
            inner: tokio::sync::Semaphore::new(permits),
        };

        #[cfg(not(feature = "_rt-tokio"))]
        crate::rt::missing_rt(permits)
    }

    pub async fn acquire(&self, permits: u32) -> AsyncSemaphoreReleaser<'_> {
        #[cfg(feature = "_rt-tokio")]
        return AsyncSemaphoreReleaser {
            inner: self
                .inner
                // Weird quirk: `tokio::sync::Semaphore` mostly uses `usize` for permit counts,
                // but `u32` for this and `try_acquire_many()`.
                .acquire_many(permits)
                .await
                .expect("BUG: we do not expose the `.close()` method"),
        };

        #[cfg(not(feature = "_rt-tokio"))]
        crate::rt::missing_rt(permits)
    }

    pub fn try_acquire(&self, permits: u32) -> Option<AsyncSemaphoreReleaser<'_>> {
        #[cfg(feature = "_rt-tokio")]
        return Some(AsyncSemaphoreReleaser {
            inner: self.inner.try_acquire_many(permits).ok()?,
        });

        #[cfg(not(feature = "_rt-tokio"))]
        crate::rt::missing_rt(permits)
    }

    pub fn release(&self, permits: usize) {
        #[cfg(feature = "_rt-tokio")]
        self.inner.add_permits(permits);

        #[cfg(not(feature = "_rt-tokio"))]
        crate::rt::missing_rt(permits);
    }
}

pub struct AsyncSemaphoreReleaser<'a> {
    #[cfg(feature = "_rt-tokio")]
    inner: tokio::sync::SemaphorePermit<'a>,

    #[cfg(not(feature = "_rt-tokio"))]
    _phantom: std::marker::PhantomData<&'a ()>,
}

impl AsyncSemaphoreReleaser<'_> {
    pub fn disarm(self) {
        #[cfg(feature = "_rt-tokio")]
        self.inner.forget();

        #[cfg(not(feature = "_rt-tokio"))]
        crate::rt::missing_rt(self._phantom);
    }
}
