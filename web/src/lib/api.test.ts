import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'

vi.mock('./crypto-store', () => ({
  getSigningEntry: vi.fn().mockResolvedValue(undefined),
  clearSigningKey: vi.fn().mockResolvedValue(undefined),
  updateBrowserSession: vi.fn().mockResolvedValue(undefined),
}))

// We need to reset modules between tests because api.ts has module-level state
let apiModule: typeof import('./api')

const mockStorage: Record<string, string> = {}
const mockSessionStorage: Record<string, string> = {}

vi.stubGlobal('localStorage', {
  getItem: (key: string) => mockStorage[key] ?? null,
  setItem: (key: string, value: string) => { mockStorage[key] = value },
  removeItem: (key: string) => { delete mockStorage[key] },
})

vi.stubGlobal('sessionStorage', {
  getItem: (key: string) => mockSessionStorage[key] ?? null,
  setItem: (key: string, value: string) => { mockSessionStorage[key] = value },
  removeItem: (key: string) => { delete mockSessionStorage[key] },
})

// Prevent navigation side effects
const originalLocation = window.location
beforeEach(() => {
  Object.defineProperty(window, 'location', {
    writable: true,
    value: { href: '/' },
  })
})

afterEach(() => {
  Object.defineProperty(window, 'location', {
    writable: true,
    value: originalLocation,
  })
  // Clear storage
  for (const key of Object.keys(mockStorage)) delete mockStorage[key]
  for (const key of Object.keys(mockSessionStorage)) delete mockSessionStorage[key]
  vi.restoreAllMocks()
})

beforeEach(async () => {
  vi.resetModules()
  apiModule = await import('./api')
})

describe('api client', () => {
  it('sends GET request with credentials', async () => {
    const mockFetch = vi.fn().mockResolvedValue({
      ok: true,
      status: 200,
      json: () => Promise.resolve({ data: 'test' }),
    })
    vi.stubGlobal('fetch', mockFetch)

    const result = await apiModule.api('/api/test')

    expect(mockFetch).toHaveBeenCalledTimes(1)
    const [url, options] = mockFetch.mock.calls[0]
    expect(url).toBe('/api/test')
    expect(options.method).toBe('GET')
    expect(options.credentials).toBe('include')
    expect(options.headers['Content-Type']).toBe('application/json')
    expect(result).toEqual({ data: 'test' })
  })

  it('sends POST with body and content-type', async () => {
    const mockFetch = vi.fn().mockResolvedValue({
      ok: true,
      status: 200,
      json: () => Promise.resolve({ id: '1' }),
    })
    vi.stubGlobal('fetch', mockFetch)

    const body = { name: 'test', value: 42 }
    await apiModule.api('/api/items', { method: 'POST', body })

    const [, options] = mockFetch.mock.calls[0]
    expect(options.method).toBe('POST')
    expect(options.headers['Content-Type']).toBe('application/json')
    expect(options.body).toBe(JSON.stringify(body))
  })

  it('throws on non-ok response', async () => {
    const mockFetch = vi.fn().mockResolvedValue({
      ok: false,
      status: 400,
      statusText: 'Bad Request',
      json: () => Promise.resolve({ error: { message: 'Invalid input' } }),
    })
    vi.stubGlobal('fetch', mockFetch)

    await expect(apiModule.api('/api/bad')).rejects.toThrow('Invalid input')
  })

  it('attempts token refresh on 401', async () => {
    const mockFetch = vi.fn()
      // First call: 401
      .mockResolvedValueOnce({
        ok: false,
        status: 401,
        json: () => Promise.resolve({ error: { message: 'Unauthorized' } }),
      })
      // Refresh call: success
      .mockResolvedValueOnce({
        ok: true,
        status: 200,
        json: () => Promise.resolve({
          permissions: ['read'],
        }),
      })
      // Retry call: success
      .mockResolvedValueOnce({
        ok: true,
        status: 200,
        json: () => Promise.resolve({ data: 'refreshed' }),
      })

    vi.stubGlobal('fetch', mockFetch)

    const result = await apiModule.api('/api/protected')

    // 3 calls: original, refresh, retry
    expect(mockFetch).toHaveBeenCalledTimes(3)
    // Verify refresh was called
    const [refreshUrl, refreshOpts] = mockFetch.mock.calls[1]
    expect(refreshUrl).toBe('/api/auth/refresh')
    expect(refreshOpts.method).toBe('POST')
    // The signing key must NOT be rotated here. The server only clears
    // the signing-key slot on a fresh login and refuses to overwrite an
    // existing one, so re-registering on refresh left the browser
    // signing with a key the server had rejected — every later request
    // failed verification and the session ended for no visible reason.
    const calledUrls = mockFetch.mock.calls.map(([url]: [string]) => url)
    expect(calledUrls).not.toContain('/api/auth/register-key')
    expect(result).toEqual({ data: 'refreshed' })
  })

  it('keeps the signing key and login state when renewal is temporarily unavailable', async () => {
    const { clearSigningKey } = await import('./crypto-store')
    const mockFetch = vi.fn()
      .mockResolvedValueOnce(new Response(null, { status: 401 }))
      .mockResolvedValueOnce(new Response(JSON.stringify({
        error: { type: 'service_unavailable', message: 'Try again' },
      }), { status: 503 }))
    vi.stubGlobal('fetch', mockFetch)
    const logout = vi.fn()
    window.addEventListener('thinkwatch:logged-out', logout)
    try {
      await expect(apiModule.api('/api/protected')).rejects.toMatchObject({ status: 503 })
      expect(clearSigningKey).not.toHaveBeenCalled()
      expect(logout).not.toHaveBeenCalled()
    } finally {
      window.removeEventListener('thinkwatch:logged-out', logout)
    }
  })

})

// main.tsx drops cached queries no screen is using on every successful
// write, so a screen never reopens onto data from before one.
describe('write notifications', () => {
  const okFetch = () =>
    vi.fn().mockResolvedValue({ ok: true, status: 200, json: () => Promise.resolve({}) })

  it('tells listeners about a successful write', async () => {
    vi.stubGlobal('fetch', okFetch())
    const listener = vi.fn()
    apiModule.onSuccessfulWrite(listener)

    await apiModule.api('/api/items', { method: 'POST', body: { name: 'a' } })

    expect(listener).toHaveBeenCalledTimes(1)
  })

  it('stays quiet for reads and for writes that fail', async () => {
    const listener = vi.fn()
    apiModule.onSuccessfulWrite(listener)

    vi.stubGlobal('fetch', okFetch())
    await apiModule.api('/api/items')

    vi.stubGlobal('fetch', vi.fn().mockResolvedValue({
      ok: false,
      status: 400,
      statusText: 'Bad Request',
      json: () => Promise.resolve({ error: { message: 'Invalid input' } }),
    }))
    await expect(apiModule.api('/api/items/1', { method: 'DELETE' })).rejects.toThrow('Invalid input')

    expect(listener).not.toHaveBeenCalled()
  })

  it('stops calling a listener that unsubscribed', async () => {
    vi.stubGlobal('fetch', okFetch())
    const listener = vi.fn()
    const unsubscribe = apiModule.onSuccessfulWrite(listener)
    unsubscribe()

    await apiModule.api('/api/items/1', { method: 'PATCH', body: {} })

    expect(listener).not.toHaveBeenCalled()
  })

  it('sends a session held at TOTP enrollment to enrollment', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue({
      ok: false,
      status: 403,
      statusText: 'Forbidden',
      json: () => Promise.resolve({
        error: { type: 'totp_enrollment_required', message: 'Two-factor authentication must be set up before continuing' },
      }),
    }))
    const listener = vi.fn()
    window.addEventListener(apiModule.TOTP_ENROLLMENT_REQUIRED_EVENT, listener)
    try {
      const err = await apiModule.api('/api/keys').catch((e: unknown) => e)
      expect(err).toBeInstanceOf(apiModule.ApiError)
      expect((err as InstanceType<typeof apiModule.ApiError>).type).toBe('totp_enrollment_required')
      expect(listener).toHaveBeenCalledTimes(1)
    } finally {
      window.removeEventListener(apiModule.TOTP_ENROLLMENT_REQUIRED_EVENT, listener)
    }
  })

  it('leaves an ordinary 403 alone', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue({
      ok: false,
      status: 403,
      statusText: 'Forbidden',
      json: () => Promise.resolve({ error: { type: 'forbidden', message: 'Missing permission' } }),
    }))
    const listener = vi.fn()
    window.addEventListener(apiModule.TOTP_ENROLLMENT_REQUIRED_EVENT, listener)
    try {
      await expect(apiModule.api('/api/keys')).rejects.toThrow('Missing permission')
      expect(listener).not.toHaveBeenCalled()
    } finally {
      window.removeEventListener(apiModule.TOTP_ENROLLMENT_REQUIRED_EVENT, listener)
    }
  })
})
