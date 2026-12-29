import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { describe, it, expect, vi, beforeAll, beforeEach } from 'vitest'
import { render, screen, waitFor, within } from '@testing-library/react'
import userEvent, { type UserEvent } from '@testing-library/user-event'
import { CreateProviderDialog, EditProviderDialog } from './provider-dialogs'
import { minSpeedFields } from './provider-min-speed'
import type { Provider } from './provider-types'

vi.mock('@/lib/api', () => ({
  api: vi.fn(),
  apiDelete: vi.fn(async () => {}),
  apiPost: vi.fn(),
  apiPatch: vi.fn(),
}))

import { api, apiDelete, apiPost, apiPatch } from '@/lib/api'

beforeAll(() => {
  // Radix Select captures the pointer and scrolls its options into view;
  // jsdom implements neither.
  Object.assign(Element.prototype, {
    hasPointerCapture: () => false,
    setPointerCapture: () => {},
    releasePointerCapture: () => {},
    scrollIntoView: () => {},
  })
})

beforeEach(() => {
  vi.clearAllMocks()
  vi.mocked(api).mockResolvedValue([])
})

async function pick(user: UserEvent, label: string, option: string) {
  await user.click(screen.getByLabelText(label))
  await user.click(await screen.findByRole('option', { name: option }))
}

async function chooseProvider(user: UserEvent, provider = 'OpenAI') {
  await user.click(screen.getByRole('button', { name: provider }));
}

function renderCreate() {
  render(<QueryClientProvider client={new QueryClient()}><CreateProviderDialog open onOpenChange={vi.fn()} onSuccess={vi.fn(async () => {})} /></QueryClientProvider>)
}

function bedrock(headers: { key: string; value: string; encrypted?: boolean }[]): Provider {
  return {
    id: 'prov-1',
    name: 'bedrock',
    display_name: 'Bedrock',
    provider_type: 'bedrock',
    base_url: 'us-east-1',
    is_active: true,
    config_json: { headers },
    min_speed_tokens_per_sec: null,
    min_speed_window_secs: 20,
    created_at: '2026-09-28T00:00:00Z',
  }
}

function renderEdit(provider: Provider) {
  render(
    <QueryClientProvider client={new QueryClient()}><EditProviderDialog open onOpenChange={vi.fn()} provider={provider} onSuccess={vi.fn(async () => {})} /></QueryClientProvider>,
  )
}

describe('CreateProviderDialog', () => {
  it('previews the authentication header as the API key is entered and cleared', async () => {
    const user = userEvent.setup()
    renderCreate()
    await chooseProvider(user)
    const key = screen.getByLabelText('API Key')
    expect(screen.queryByText('Authorization')).not.toBeInTheDocument()

    await user.type(key, 'example-key')
    expect(screen.getByText('Authorization')).toBeVisible()
    expect(screen.getByText('Bearer ●●●●●●●●●●')).toBeVisible()
    expect(screen.queryByText('Bearer example-key')).not.toBeInTheDocument()

    await user.clear(key)
    expect(screen.queryByText('Authorization')).not.toBeInTheDocument()
  })

  it('saves a deployment proxy, concurrency, and a Core usage limit', async () => {
    const user = userEvent.setup()
    vi.mocked(api).mockResolvedValueOnce(['office'])
    renderCreate()
    await chooseProvider(user)

    await user.type(screen.getByLabelText('API Key'), 'test-key')
    await user.click(screen.getByLabelText('Outbound proxy'))
    await user.click(await screen.findByRole('option', { name: 'office' }))
    await user.type(screen.getByLabelText('Maximum concurrent requests'), '2')
    await user.click(screen.getByRole('button', { name: 'Add usage limit' }))
    await user.type(screen.getByLabelText('Maximum', { exact: true }), '50')
    await user.click(screen.getByRole('button', { name: 'Create Provider' }))
    expect(apiPost).toHaveBeenLastCalledWith('/api/admin/providers', expect.objectContaining({
      config: expect.objectContaining({ options: expect.objectContaining({
        proxy: 'office',
        max_concurrent: 2,
        limits: [{ per: 'hour', requests: 50 }],
      }) }),
    }))
  })

  it('uses the shared provider presets and saves an Azure v1 connection', async () => {
    const user = userEvent.setup()
    renderCreate()

    expect(within(screen.getByRole('group', { name: 'Model Vendors' })).getAllByRole('button')).toHaveLength(5)
    expect(within(screen.getByRole('group', { name: 'Platforms and Relays' })).getAllByRole('button')).toHaveLength(7)
    expect(within(screen.getByRole('group', { name: 'Custom' })).getAllByRole('button')).toHaveLength(1)
    expect(screen.queryByRole('button', { name: 'Ollama' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Create Provider' })).not.toBeInTheDocument()
    await chooseProvider(user, 'Azure OpenAI')

    await user.type(screen.getByLabelText('Name'), 'azure-prod')
    await user.type(screen.getByLabelText('Azure Endpoint'), 'https://example.openai.azure.com/openai/v1')
    await user.type(screen.getByLabelText('API Key'), 'test-key')
    expect(screen.getByText('api-key')).toBeVisible()
    expect(screen.getByText('●●●●●●●●●●')).toBeVisible()
    await user.click(screen.getByRole('button', { name: 'Create Provider' }))

    expect(apiPost).toHaveBeenCalledWith('/api/admin/providers', expect.objectContaining({
      provider_type: 'azure_v1',
      base_url: 'https://example.openai.azure.com/openai/v1',
      headers: [{ key: 'api-key', value: 'test-key' }],
      config: { preset: 'azure', upstream_protocol: 'openai-responses' },
    }))
  })

  it('retries saving the same ChatGPT approval without sending credentials from the browser', async () => {
    const user = userEvent.setup()
    vi.mocked(apiPost).mockResolvedValueOnce({
      id: 'device-login',
      user_code: 'TEST-CODE',
      verification_url: 'https://auth.openai.com/codex/device',
    }).mockRejectedValueOnce(new Error('Could not save the provider')).mockResolvedValueOnce({})
    vi.mocked(api).mockResolvedValueOnce([]).mockResolvedValueOnce({ status: 'approved' })
    renderCreate()
    await chooseProvider(user)

    await pick(user, 'Authentication Mode', 'ChatGPT account')
    expect(screen.queryByLabelText('API Key')).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Create Provider' })).toBeDisabled()
    await user.click(screen.getByRole('button', { name: 'Sign in' }))
    expect(await screen.findByText('TEST-CODE')).toBeInTheDocument()
    await screen.findByText('Account authorized. Save to connect this provider.', {}, { timeout: 4000 })
    await user.click(screen.getByRole('button', { name: 'Back' }))
    await chooseProvider(user)
    expect(screen.getByText('Account authorized. Save to connect this provider.')).toBeVisible()
    expect(apiDelete).not.toHaveBeenCalled()
    await user.click(screen.getByRole('button', { name: 'Create Provider' }))
    expect(await screen.findByText('Could not save the provider')).toBeVisible()
    const firstPayload = vi.mocked(apiPost).mock.lastCall?.[1]
    await user.click(screen.getByRole('button', { name: 'Create Provider' }))
    expect(apiPost).toHaveBeenLastCalledWith('/api/admin/providers', firstPayload)
    expect(firstPayload).toEqual(expect.objectContaining({
      provider_type: 'chatgpt',
      account_login_id: 'device-login',
      headers: [],
    }))
    expect(vi.mocked(apiPost).mock.lastCall?.[1]).not.toHaveProperty('config.upstream_protocol')
  })

  it('imports ChatGPT refresh and access tokens via auth.json paste and saves the provider', async () => {
    const user = userEvent.setup()
    vi.mocked(apiPost)
      .mockResolvedValueOnce({
        id: 'imported-login',
        account: { email: 'team@example.com', plan: 'enterprise', needs_login: false },
      })
      .mockResolvedValueOnce({})
    renderCreate()
    await chooseProvider(user)

    await pick(user, 'Authentication Mode', 'ChatGPT account')
    await user.click(screen.getByRole('tab', { name: 'Import tokens' }))
    await user.click(screen.getByText('Paste from auth.json to auto-fill'))
    const textarea = screen.getByPlaceholderText(/refresh_token/)
    await user.click(textarea)
    await user.paste('{"tokens":{"refresh_token":"rt-imported","access_token":"at-imported","account_id":"acc-1"}}')
    await user.click(screen.getByRole('button', { name: 'Parse & fill' }))

    expect(screen.getByLabelText('Refresh Token')).toHaveValue('rt-imported')
    expect(screen.getByLabelText('Access Token (optional)')).toHaveValue('at-imported')
    expect(screen.getByLabelText('Account ID (optional)')).toHaveValue('acc-1')

    await user.click(screen.getByRole('button', { name: 'Verify & import' }))
    expect(apiPost).toHaveBeenCalledWith('/api/admin/providers/chatgpt-import', {
      provider_id: undefined,
      proxy: null,
      refresh_token: 'rt-imported',
      access_token: 'at-imported',
      account_id: 'acc-1',
    })
    expect(await screen.findByText('team@example.com')).toBeVisible()
    expect(screen.getByText('Enterprise')).toBeVisible()
    expect(screen.getByText('Account authorized. Save to connect this provider.')).toBeVisible()

    await user.click(screen.getByRole('button', { name: 'Create Provider' }))
    expect(apiPost).toHaveBeenLastCalledWith('/api/admin/providers', expect.objectContaining({
      provider_type: 'chatgpt',
      account_login_id: 'imported-login',
    }))
  })

  it('cancels a pending authorization when changing the Z.ai site', async () => {
    const user = userEvent.setup()
    vi.mocked(apiPost).mockResolvedValueOnce({
      id: 'zai-login',
      authorize_url: 'https://zcode.z.ai/authorize',
    })
    renderCreate()

    await chooseProvider(user, 'Z.ai / BigModel')
    await pick(user, 'Authentication Mode', 'Z.ai / BigModel account')
    await user.click(screen.getByRole('button', { name: 'Sign in' }))
    expect(await screen.findByRole('link', { name: 'Open authorization page' })).toBeInTheDocument()
    await pick(user, 'Site', 'BigModel')

    expect(apiDelete).toHaveBeenCalledWith('/api/admin/providers/account-login/zai-login')
    expect(screen.getByRole('button', { name: 'Create Provider' })).toBeDisabled()
    await user.click(screen.getByRole('button', { name: 'Sign in' }))
    expect(apiPost).toHaveBeenLastCalledWith('/api/admin/providers/account-login',
      expect.objectContaining({ kind: 'bigmodel' }))
  })

  it('finds providers by search aliases and selects the result with Enter', async () => {
    const user = userEvent.setup()
    renderCreate()
    const picker = screen.getByRole('searchbox', { name: 'Search providers' })
    expect(picker).toHaveFocus()
    await user.type(picker, 'hosted on AWS')
    expect(screen.getByRole('button', { name: 'Amazon Bedrock' })).toBeVisible()
    expect(screen.queryByRole('button', { name: 'Azure OpenAI' })).not.toBeInTheDocument()
    await user.clear(picker)
    await user.type(picker, 'foundry')
    expect(screen.getByRole('button', { name: 'Azure OpenAI', description: 'OpenAI models on Azure' })).toBeVisible()
    expect(screen.queryByRole('button', { name: 'OpenAI' })).not.toBeInTheDocument()
    await user.keyboard('{Enter}')
    expect(screen.queryByRole('searchbox')).not.toBeInTheDocument()
    expect(screen.getByLabelText('Azure Endpoint')).toBeInTheDocument()
  })

  it('starts TrustedRouter with its address and an app title that can be removed', async () => {
    const user = userEvent.setup()
    renderCreate()

    await chooseProvider(user, 'TrustedRouter')
    await user.type(screen.getByLabelText('API Key'), 'test-key')
    expect(screen.getByDisplayValue('X-Title')).toBeVisible()
    await user.click(screen.getByRole('button', { name: 'Test Connection' }))
    expect(apiPost).toHaveBeenCalledWith('/api/admin/providers/test', expect.objectContaining({
      provider_type: 'openai',
      base_url: 'https://api.trustedrouter.com',
      headers: [
        { key: 'Authorization', value: 'Bearer test-key' },
        { key: 'X-Title', value: 'ThinkWatch' },
      ],
      config: { preset: 'trustedrouter' },
    }))

    await user.clear(screen.getByDisplayValue('X-Title'))
    await user.click(screen.getByRole('button', { name: 'Create Provider' }))
    expect(apiPost).toHaveBeenLastCalledWith('/api/admin/providers', expect.objectContaining({
      name: 'trustedrouter',
      headers: [{ key: 'Authorization', value: 'Bearer test-key' }],
    }))
  })

  it('keeps the TrustedRouter title out of other providers', async () => {
    const user = userEvent.setup()
    renderCreate()

    await chooseProvider(user, 'TrustedRouter')
    await user.type(screen.getByLabelText('API Key'), 'test-key')
    await user.click(screen.getByRole('button', { name: 'Back' }))
    await chooseProvider(user, 'OpenRouter')
    expect(screen.getByLabelText('API Key')).toHaveValue('')
    expect(screen.queryByDisplayValue('X-Title')).not.toBeInTheDocument()
  })

  it('switches the Z.ai preset to the BigModel endpoint', async () => {
    const user = userEvent.setup()
    renderCreate()

    await chooseProvider(user, 'Z.ai / BigModel')
    await pick(user, 'Site', 'BigModel')
    await user.type(screen.getByLabelText('API Key'), 'test-key')
    await user.click(screen.getByRole('button', { name: 'Test Connection' }))

    expect(apiPost).toHaveBeenCalledWith('/api/admin/providers/test', expect.objectContaining({
      provider_type: 'anthropic',
      base_url: 'https://open.bigmodel.cn/api/anthropic',
      config: { preset: 'zai', upstream_protocol: 'anthropic' },
    }))
  })

  it('creates a Bedrock provider that authenticates with an API key', async () => {
    const user = userEvent.setup()
    renderCreate()

    await chooseProvider(user, 'Amazon Bedrock')
    await user.type(screen.getByLabelText('Name'), 'bedrock-prod')
    await pick(user, 'Authentication Mode', 'Bedrock API Key')
    // Without the key the test would be signed with the instance role.
    expect(screen.getByRole('button', { name: 'Test Connection' })).toBeDisabled()
    await user.type(screen.getByLabelText('API Key'), 'ABSK-test')
    expect(screen.getByRole('button', { name: 'Test Connection' })).toBeEnabled()
    await user.click(screen.getByRole('button', { name: 'Create Provider' }))

    // The key is a bearer token in the headers, and there are no AWS keys.
    expect(apiPost).toHaveBeenCalledWith('/api/admin/providers', {
      name: 'bedrock-prod',
      display_name: '',
      provider_type: 'bedrock',
      base_url: 'us-east-1',
      headers: [{ key: 'Authorization', value: 'Bearer ABSK-test' }],
      min_speed_tokens_per_sec: null,
      min_speed_window_secs: 20,
    })
  })

  it('creates a provider with the slowest generation its streams may keep up', async () => {
    const user = userEvent.setup()
    renderCreate()

    await chooseProvider(user, 'Custom')
    await user.type(screen.getByLabelText('Name'), 'local-vllm')
    await user.type(screen.getByLabelText('Base URL'), 'https://api.example.com')
    const rate = screen.getByLabelText('Generation speed (tokens/s)')
    const window = screen.getByLabelText('Window (seconds)')
    expect(rate).toHaveValue('')
    expect(window).toHaveValue('20')
    await user.type(rate, '15')
    await user.clear(window)
    await user.type(window, '30')
    await user.click(screen.getByRole('button', { name: 'Create Provider' }))

    expect(apiPost).toHaveBeenCalledWith(
      '/api/admin/providers',
      expect.objectContaining({ name: 'local-vllm', min_speed_tokens_per_sec: 15, min_speed_window_secs: 30 }),
    )
  })

  it('focuses an invalid field in the network column on save', async () => {
    const user = userEvent.setup()
    renderCreate()
    await chooseProvider(user)
    await user.type(screen.getByLabelText('API Key'), 'test-key')
    const window = screen.getByLabelText('Window (seconds)')
    await user.clear(window)
    await user.type(window, '121')
    await user.click(screen.getByRole('button', { name: 'Create Provider' }))
    expect(apiPost).not.toHaveBeenCalled()
    expect(screen.getByText(/whole number from 1 to 1000/)).toBeVisible()
    await waitFor(() => expect(screen.getByLabelText('Window (seconds)')).toHaveFocus())
  })

  it('tests a Bedrock provider with the access keys typed into the form', async () => {
    const user = userEvent.setup()
    renderCreate()

    await chooseProvider(user, 'Amazon Bedrock')
    const test = screen.getByRole('button', { name: 'Test Connection' })
    await user.type(screen.getByLabelText('Access Key ID'), 'AKIA-test')
    expect(test).toBeDisabled()
    await user.type(screen.getByLabelText('Secret Access Key'), 'secret')
    await user.click(test)

    expect(apiPost).toHaveBeenCalledWith('/api/admin/providers/test', {
      provider_type: 'bedrock',
      base_url: 'us-east-1',
      headers: [],
      config: { aws_access_key_id: 'AKIA-test', aws_secret_access_key: 'secret' },
    })
  })

  it('tests a Bedrock provider on the instance role with nothing but its region', async () => {
    const user = userEvent.setup()
    renderCreate()

    await chooseProvider(user, 'Amazon Bedrock')
    await pick(user, 'Authentication Mode', 'EC2 Instance Role (IMDSv2)')
    await user.click(screen.getByRole('button', { name: 'Test Connection' }))

    expect(apiPost).toHaveBeenCalledWith('/api/admin/providers/test', {
      provider_type: 'bedrock',
      base_url: 'us-east-1',
      headers: [],
    })
  })

  // A Bedrock provider that sends `Authorization` is never signed, so a
  // key left behind would quietly override the access keys.
  it('drops the key when the provider switches to access keys', async () => {
    const user = userEvent.setup()
    renderCreate()

    await chooseProvider(user, 'Amazon Bedrock')
    await user.type(screen.getByLabelText('Name'), 'bedrock-prod')
    await pick(user, 'Authentication Mode', 'Bedrock API Key')
    await user.type(screen.getByLabelText('API Key'), 'ABSK-test')
    await pick(user, 'Authentication Mode', 'Access Key / Secret Key')
    await user.type(screen.getByLabelText('Access Key ID'), 'AKIA-test')
    await user.type(screen.getByLabelText('Secret Access Key'), 'secret')
    await user.click(screen.getByRole('button', { name: 'Create Provider' }))

    expect(apiPost).toHaveBeenCalledWith(
      '/api/admin/providers',
      expect.objectContaining({
        headers: [],
        config: { aws_access_key_id: 'AKIA-test', aws_secret_access_key: 'secret' },
      }),
    )
  })
})

describe('EditProviderDialog', () => {
  it('previews and preserves an encrypted authentication header with its saved spelling', async () => {
    const user = userEvent.setup()
    renderEdit({
      ...bedrock([{ key: 'authorization', value: '', encrypted: true }]),
      name: 'openai',
      display_name: 'OpenAI',
      provider_type: 'openai',
      base_url: 'https://api.openai.com',
    })

    const key = screen.getByLabelText('API Key')
    expect(key).toHaveValue('')
    expect(screen.getByText('authorization')).toBeVisible()
    expect(screen.getByText('Saved — leave blank to keep')).toBeVisible()
    await user.type(key, 'replacement-key')
    expect(screen.getByText('Bearer ●●●●●●●●●●')).toBeVisible()
    await user.clear(key)
    expect(screen.getByText('Saved — leave blank to keep')).toBeVisible()
    await user.click(screen.getByRole('button', { name: 'Save' }))
    expect(apiPatch).toHaveBeenCalledWith('/api/admin/providers/prov-1', expect.objectContaining({
      headers: [{ key: 'authorization', value: '' }],
    }))
  })

  it('reads ChatGPT quota and reset credits, retries with the same idempotency key, and reloads after use', async () => {
    const user = userEvent.setup()
    let used = false
    vi.mocked(api).mockImplementation(async (path: string) => {
      if (path === '/api/admin/providers/proxies') return []
      if (path === '/api/admin/providers/prov-1/subscription-quota') {
        return {
          windows: [{ window: 'weekly', used_percent: used ? 0 : 100, resets_at_ms: null }],
          reset_credits: used ? 0 : 1,
        }
      }
      if (path === '/api/admin/providers/prov-1/subscription-resets') {
        return {
          available_count: used ? 0 : 1,
          credits: [
            {
              id: 'rc-1',
              reset_type: 'codex',
              status: used ? 'redeemed' : 'available',
              granted_at: '2026-10-01T00:00:00Z',
              expires_at: '2026-12-31T00:00:00Z',
              title: 'Weekly reset credit',
            },
            {
              id: 'rc-2',
              reset_type: 'codex',
              status: 'expired',
              granted_at: '2026-09-01T00:00:00Z',
              title: 'Old reset credit',
            },
          ],
        }
      }
      return []
    })
    vi.mocked(apiPost)
      .mockRejectedValueOnce(new Error('Network hiccup'))
      .mockImplementationOnce(async () => {
        used = true
        return { code: 'reset', windows_reset: 1 }
      })

    renderEdit({ ...bedrock([]), provider_type: 'chatgpt' })
    await user.click(screen.getByRole('button', { name: 'Read subscription quota' }))
    expect(api).toHaveBeenCalledWith('/api/admin/providers/prov-1/subscription-quota')
    expect(api).toHaveBeenCalledWith('/api/admin/providers/prov-1/subscription-resets')
    expect(await screen.findByText('100%')).toBeInTheDocument()
    expect(screen.getByText('Quota reset credits · 1 available')).toBeInTheDocument()
    expect(screen.getByText('Available · Expires 2026-12-31')).toBeInTheDocument()

    // 过期卡不能使用，可用卡可以打开确认弹窗
    const useButtons = screen.getAllByRole('button', { name: 'Use…' })
    expect(useButtons[0]).toBeEnabled()
    expect(useButtons[1]).toBeDisabled()

    await user.click(useButtons[0])
    expect(await screen.findByText('Use a quota reset credit')).toBeInTheDocument()

    // 首次提交失败后保留确认框并提示错误
    await user.click(screen.getByRole('button', { name: 'Use' }))
    expect(await screen.findByText('Network hiccup')).toBeVisible()
    const firstCall = vi.mocked(apiPost).mock.calls[0]
    expect(firstCall?.[0]).toBe('/api/admin/providers/prov-1/subscription-resets')
    expect(firstCall?.[1]).toEqual({
      credit_id: 'rc-1',
      idempotency_key: expect.stringMatching(/^prov-1:rc-1:\d+$/),
    })

    // 同一确认框内重试必须复用同一个幂等键，成功后自动刷新额度与重置卡
    await user.click(screen.getByRole('button', { name: 'Use' }))
    expect(vi.mocked(apiPost).mock.calls[1]).toEqual(firstCall)
    expect(await screen.findByText('0%')).toBeInTheDocument()
    expect(screen.getByText('Quota reset credits · 0 available')).toBeInTheDocument()
  })

  it('does not request reset credits for a non-ChatGPT subscription provider', async () => {
    const user = userEvent.setup()
    vi.mocked(api).mockImplementation(async (path: string) => {
      if (path === '/api/admin/providers/prov-1/subscription-quota') {
        return {
          windows: [{ window: '5h', used_percent: 42, resets_at_ms: null }],
          reset_credits: null,
        }
      }
      return []
    })

    renderEdit({
      ...bedrock([]),
      provider_type: 'anthropic',
      base_url: 'https://api.z.ai/api/anthropic',
      config_json: { preset: 'zai', headers: [] },
    })
    await user.click(screen.getByRole('button', { name: 'Read subscription quota' }))
    expect(await screen.findByText('42%')).toBeInTheDocument()
    expect(api).not.toHaveBeenCalledWith('/api/admin/providers/prov-1/subscription-resets')
    expect(screen.queryByText(/Quota reset credits/)).not.toBeInTheDocument()
  })

  it('replaces a saved Bedrock API key', async () => {
    const user = userEvent.setup()
    renderEdit(bedrock([{ key: 'Authorization', value: '', encrypted: true }]))

    expect(screen.getByLabelText('AWS Region')).toHaveValue('us-east-1')
    expect(screen.getByRole('button', { name: 'Test Connection' })).toBeInTheDocument()
    const key = screen.getByLabelText('API Key')
    expect(key).toHaveAttribute('placeholder', 'Saved — leave blank to keep')
    await user.type(key, 'ABSK-new')
    await user.click(screen.getByRole('button', { name: 'Save' }))

    expect(apiPatch).toHaveBeenCalledWith('/api/admin/providers/prov-1', {
      display_name: 'Bedrock',
      base_url: 'us-east-1',
      headers: [{ key: 'Authorization', value: 'Bearer ABSK-new' }],
      min_speed_tokens_per_sec: null,
      min_speed_window_secs: 20,
    })
  })

  // A blank value is what keeps the saved key; a bare "Bearer " would
  // replace it with nothing.
  it('keeps the saved key when the field is typed in and cleared again', async () => {
    const user = userEvent.setup()
    renderEdit(bedrock([{ key: 'Authorization', value: '', encrypted: true }]))

    const key = screen.getByLabelText('API Key')
    await user.type(key, 'x')
    await user.clear(key)
    await user.click(screen.getByRole('button', { name: 'Save' }))

    expect(apiPatch).toHaveBeenCalledWith(
      '/api/admin/providers/prov-1',
      expect.objectContaining({ headers: [{ key: 'Authorization', value: '' }] }),
    )
  })

  it('tests a Bedrock provider that signs its requests with the keys it saved', async () => {
    const user = userEvent.setup()
    renderEdit(bedrock([]))

    expect(screen.queryByLabelText('API Key')).not.toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Test Connection' }))

    // The saved keys never reach the dialog: the server signs with them.
    expect(apiPost).toHaveBeenCalledWith('/api/admin/providers/test', {
      provider_type: 'bedrock',
      base_url: 'us-east-1',
      headers: [],
      provider_id: 'prov-1',
    })
  })

  it('sets the slowest generation a stream may keep up', async () => {
    const user = userEvent.setup()
    renderEdit(bedrock([]))

    const rate = screen.getByLabelText('Generation speed (tokens/s)')
    const window = screen.getByLabelText('Window (seconds)')
    expect(rate).toHaveValue('')
    expect(window).toHaveValue('20')
    await user.type(rate, '15')
    await user.clear(window)
    await user.type(window, '30')
    await user.click(screen.getByRole('button', { name: 'Save' }))

    expect(apiPatch).toHaveBeenCalledWith(
      '/api/admin/providers/prov-1',
      expect.objectContaining({ min_speed_tokens_per_sec: 15, min_speed_window_secs: 30 }),
    )
  })

  it('turns the minimum off when the speed is cleared', async () => {
    const user = userEvent.setup()
    renderEdit({ ...bedrock([]), min_speed_tokens_per_sec: 15, min_speed_window_secs: 30 })

    const rate = screen.getByLabelText('Generation speed (tokens/s)')
    expect(rate).toHaveValue('15')
    await user.clear(rate)
    await user.click(screen.getByRole('button', { name: 'Save' }))

    expect(apiPatch).toHaveBeenCalledWith(
      '/api/admin/providers/prov-1',
      expect.objectContaining({ min_speed_tokens_per_sec: null, min_speed_window_secs: 30 }),
    )
  })

  it('will not save a speed or window out of range', async () => {
    const user = userEvent.setup()
    renderEdit(bedrock([]))

    await user.type(screen.getByLabelText('Generation speed (tokens/s)'), '1001')
    expect(screen.getByText(/whole number from 1 to 1000/)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Save' })).toBeDisabled()
  })

  it('edits OAuth provider preserving blank refresh token and saves new Core options', async () => {
    const user = userEvent.setup()
    renderEdit({
      id: 'prov-oauth',
      name: 'custom-oauth',
      display_name: 'Custom OAuth',
      provider_type: 'custom',
      base_url: 'https://api.example.com',
      is_active: true,
      config_json: {
        preset: 'custom',
        oauth_meta: {
          endpoint: 'https://auth.example.com/oauth/token',
          client_id: 'cid-1',
          refresh_before: '5m',
          has_refresh_token: true,
          has_client_secret: true,
          needs_login: false,
        },
        headers: [],
      },
      min_speed_tokens_per_sec: null,
      min_speed_window_secs: 20,
      created_at: '2026-01-01T00:00:00Z',
    })

    expect(screen.getByLabelText('Token endpoint')).toHaveValue('https://auth.example.com/oauth/token')
    expect(screen.getByLabelText('Refresh token')).toHaveAttribute('placeholder', 'Saved — leave blank to keep')
    await user.click(screen.getByRole('checkbox', { name: /Carry client prompt_cache_key across protocols/ }))
    await user.type(screen.getByLabelText('Reasoning history group'), 'team-cluster')
    await user.click(screen.getByRole('button', { name: 'Save' }))

    expect(apiPatch).toHaveBeenCalledWith(
      '/api/admin/providers/prov-oauth',
      expect.objectContaining({
        options: expect.objectContaining({
          use_client_prompt_cache_key: true,
          reasoning_history: 'auto',
          reasoning_history_group: 'team-cluster',
          on_proxy_fail: 'fail',
        }),
      }),
    )
  })
})

describe('minSpeedFields', () => {
  it('takes whole numbers in range, and a blank speed as off', () => {
    expect(minSpeedFields('', '20')).toEqual({ min_speed_tokens_per_sec: null, min_speed_window_secs: 20 })
    expect(minSpeedFields(' 1000 ', '5')).toEqual({ min_speed_tokens_per_sec: 1000, min_speed_window_secs: 5 })
    expect(minSpeedFields('1', '120')).toEqual({ min_speed_tokens_per_sec: 1, min_speed_window_secs: 120 })
    for (const [rate, window] of [['0', '20'], ['1001', '20'], ['1.5', '20'], ['x', '20'], ['', '4'], ['', '121'], ['', '']]) {
      expect(minSpeedFields(rate, window), `${rate} / ${window}`).toBeNull()
    }
  })
})
