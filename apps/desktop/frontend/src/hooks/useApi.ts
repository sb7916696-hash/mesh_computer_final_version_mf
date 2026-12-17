import { useCallback, useEffect, useRef, useState } from 'react'

export interface UseApiResult<T> {
  data: T | null
  /** True until the first attempt settles; later polls never re-enter it. */
  loading: boolean
  /** Last failure. `data` is kept so a view can show the stale snapshot. */
  error: Error | null
  refetch: () => void
}

/**
 * Poll one reader on a fixed interval.
 *
 *  * nothing is requested while `document.hidden` and the view is refreshed
 *    immediately when the window becomes visible again;
 *  * a request never overlaps the previous one, so a slow service cannot
 *    build a queue of calls;
 *  * `intervalMs <= 0` means "read once, no poll";
 *  * a failed read keeps the previous snapshot and only records the error.
 *
 * A manual refetch that lands while a request is in flight is coalesced into
 * exactly one follow-up read rather than a second concurrent one.
 */
export function useApi<T>(fetcher: () => Promise<T>, intervalMs = 5000): UseApiResult<T> {
  const [data, setData] = useState<T | null>(null)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<Error | null>(null)

  const fetcherRef = useRef(fetcher)
  fetcherRef.current = fetcher

  const inFlight = useRef(false)
  const queued = useRef(false)
  const mounted = useRef(true)

  const run = useCallback(async (queueIfBusy = false) => {
    if (inFlight.current) {
      if (queueIfBusy) queued.current = true
      return
    }
    inFlight.current = true
    try {
      do {
        queued.current = false
        try {
          const result = await fetcherRef.current()
          if (!mounted.current) return
          setData(result)
          setError(null)
        } catch (e) {
          if (!mounted.current) return
          setError(e instanceof Error ? e : new Error(String(e)))
        }
        if (mounted.current) setLoading(false)
      } while (queued.current && mounted.current)
    } finally {
      inFlight.current = false
    }
  }, [])

  useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
    }
  }, [])

  useEffect(() => {
    let cancelled = false
    let timer: number | null = null

    const clearTimer = () => {
      if (timer !== null) {
        window.clearTimeout(timer)
        timer = null
      }
    }

    const schedule = () => {
      clearTimer()
      if (cancelled || intervalMs <= 0) return
      timer = window.setTimeout(tick, intervalMs)
    }

    const tick = () => {
      if (cancelled) return
      if (document.hidden || inFlight.current) {
        schedule()
        return
      }
      void run().finally(() => {
        if (!cancelled) schedule()
      })
    }

    const onVisibility = () => {
      if (cancelled) return
      clearTimer()
      if (document.hidden) return
      void run().finally(() => {
        if (!cancelled) schedule()
      })
    }

    void run().finally(() => {
      if (!cancelled) schedule()
    })
    document.addEventListener('visibilitychange', onVisibility)

    return () => {
      cancelled = true
      clearTimer()
      document.removeEventListener('visibilitychange', onVisibility)
    }
  }, [run, intervalMs])

  const refetch = useCallback(() => {
    void run(true)
  }, [run])

  return { data, loading, error, refetch }
}
