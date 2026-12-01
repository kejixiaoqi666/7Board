import { useState, type FormEvent } from 'react'
import { useAdminApi } from '../api/client'
import { normalizeError, type AdminApiError } from '../api/contract'
import { navigate } from '../lib/router'
import { setSession } from '../lib/session'

function loginMessage(err: AdminApiError): string {
  switch (err.kind) {
    case 'unauthorized':
      return '邮箱或密码不正确。'
    case 'forbidden':
      return '该账号不是管理员，或已被禁止登录。'
    case 'rate_limited':
      return '尝试次数过多，请稍后再试。'
    case 'unavailable':
      return '管理服务暂不可用（503），请稍后重试。'
    case 'timeout':
      return '请求超时，请重试。'
    case 'network':
      return '网络错误，无法连接管理接口。'
    default:
      return `登录失败（${err.code}）。`
  }
}

export function LoginPage({ notice }: { notice?: string }) {
  const api = useAdminApi()
  const [email, setEmail] = useState('')
  const [password, setPassword] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  async function submit(e: FormEvent) {
    e.preventDefault()
    if (busy) return
    if (!email.trim() || !password) {
      setError('请输入邮箱和密码。')
      return
    }
    setBusy(true)
    setError(null)
    try {
      const session = await api.login({ email: email.trim(), password })
      // authData 存裸 token；SDK 发请求时自行加 "Bearer "。
      setSession({ authData: session.token, email: email.trim() })
      setPassword('')
      navigate('/', true)
    } catch (err) {
      setError(loginMessage(normalizeError(err)))
    } finally {
      setBusy(false)
    }
  }

  return (
    <main className="login-wrap">
      <form className="login-card" onSubmit={submit} noValidate>
        <div className="login-mark" aria-hidden="true">7B</div>
        <h1>管理端登录</h1>
        <p className="muted">使用管理员账号登录 7Board 控制台。</p>
        {notice ? <div className="banner banner-degraded" role="status">{notice}</div> : null}
        {error ? <div className="form-error" role="alert">{error}</div> : null}
        <label>
          <span>邮箱</span>
          <input
            type="email"
            autoComplete="username"
            value={email}
            onChange={(e) => setEmail(e.target.value)}
            disabled={busy}
            autoFocus
          />
        </label>
        <label>
          <span>密码</span>
          <input
            type="password"
            autoComplete="current-password"
            value={password}
            onChange={(e) => setPassword(e.target.value)}
            disabled={busy}
          />
        </label>
        <button className="btn btn-primary btn-block" type="submit" disabled={busy}>
          {busy ? '登录中…' : '登录'}
        </button>
      </form>
    </main>
  )
}
