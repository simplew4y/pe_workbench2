import { useCallback, useEffect, useRef, useState } from 'react'
import { live, projectId } from './deskApi'

type Alert = {
  id: string
  kind: string
  level: string
  read: boolean
  meta?: { reviewed?: boolean; resolvedAt?: string; triggered?: boolean }
}
const preference = 'desk.desktop.' + projectId
const recent = preference + '.sent'
const permission = () => ('Notification' in window ? Notification.permission : 'unavailable')
function enabled() {
  try {
    return permission() === 'granted' && localStorage.getItem(preference) !== 'off'
  } catch {
    return false
  }
}

function openInbox() {
  if (location.hash === '#today/pending') window.dispatchEvent(new PopStateEvent('popstate'))
  else location.hash = 'today/pending'
}

// Use an isolated scope: the notification worker has no control over the application.
let registering: Promise<ServiceWorkerRegistration> | undefined
async function worker() {
  const registration = await navigator.serviceWorker.register('/desk-notifications.js', {
    scope: '/desk-notifications/',
  })
  if (!registration.active) {
    const pending = registration.installing || registration.waiting
    if (!pending) throw new Error('通知服务未启动')
    await new Promise<void>((resolve, reject) => {
      const changed = () => {
        if (pending.state !== 'activated' && pending.state !== 'redundant') return
        pending.removeEventListener('statechange', changed)
        if (pending.state === 'activated') resolve()
        else reject(new Error('通知服务未启动'))
      }
      pending.addEventListener('statechange', changed)
      changed()
    })
  }
  return registration
}

async function present(id: string, body: string) {
  const options = { body, tag: preference + ':' + id, data: { project: projectId } }
  if ('serviceWorker' in navigator) {
    try {
      const registration = await (registering ??= worker())
      await registration.showNotification('投研工作台', options)
      return
    } catch {
      registering = undefined
    }
  }
  const popup = new Notification('投研工作台', options)
  popup.onclick = () => {
    window.focus()
    openInbox()
    popup.close()
  }
}

// A server event is broadcast to every open tab. Keep only opaque IDs on this device.
export async function desktopAlert(id: string, body: string) {
  if (!live || !enabled()) return
  const send = async () => {
    const delivered: string[] = JSON.parse(localStorage.getItem(recent) || '[]')
    if (!enabled() || delivered.includes(id)) return
    await present(id, body)
    localStorage.setItem(recent, JSON.stringify([...delivered.slice(-199), id]))
  }
  try {
    if (navigator.locks) await navigator.locks.request(recent, send)
    else await send()
  } catch {
    // Permission may have been revoked. The original remains unread in the inbox.
  }
}

export function announce(n: Alert) {
  if (n.read || n.meta?.reviewed || n.meta?.resolvedAt) return
  if (n.kind === 'plan') {
    void desktopAlert(
      n.id,
      n.level === 'info' ? '研究计划已完成，点击查看结果。' : '研究计划有待核对的结果，点击查看。',
    )
  } else if (n.kind === 'desk-market') {
    void desktopAlert(
      n.id,
      n.meta?.triggered === false
        ? '行情跟踪已更新，本次未达到提醒条件。'
        : '行情已达到跟踪条件，点击查看详情。',
    )
  }
}

export function useDeskNotifications() {
  useEffect(() => {
    if (!live || !('serviceWorker' in navigator)) return
    const clicked = (e: MessageEvent) => {
      if (e.data?.type === 'desk.openInbox' && e.data.project === projectId) openInbox()
    }
    navigator.serviceWorker.addEventListener('message', clicked)
    return () => navigator.serviceWorker.removeEventListener('message', clicked)
  }, [])
  const newest = useRef<string | null | undefined>(undefined)
  return useCallback((notes: Alert[]) => {
    // An initial load must never replay inbox history. A reconnect may fill an SSE gap.
    const previous = newest.current
    newest.current = notes[0]?.id ?? null
    if (previous === undefined) return
    const boundary = previous === null ? notes.length : notes.findIndex((item) => item.id === previous)
    if (boundary > 0) notes.slice(0, boundary).reverse().forEach(announce)
  }, [])
}

export function DesktopNotifications() {
  const [access, setAccess] = useState(permission)
  const [on, setOn] = useState(enabled)
  const [status, setStatus] = useState('')
  const [busy, setBusy] = useState(false)
  useEffect(() => {
    const update = () => {
      setAccess(permission())
      setOn(enabled())
    }
    window.addEventListener('focus', update)
    window.addEventListener('storage', update)
    return () => {
      window.removeEventListener('focus', update)
      window.removeEventListener('storage', update)
    }
  }, [])
  const change = async (test: boolean) => {
    setBusy(true)
    setStatus('')
    try {
      if (test) {
        await present('test', '桌面通知测试成功。点击可返回本项目通知中心。')
        setStatus('已提交测试通知。如未显示，请检查系统通知设置或专注模式。')
      } else if (on) {
        localStorage.setItem(preference, 'off')
      } else {
        if (permission() === 'default') await Notification.requestPermission()
        if (permission() === 'granted') localStorage.setItem(preference, 'on')
        else if (permission() === 'default') setStatus('暂未授权，仍可在通知中心查看。')
      }
    } catch {
      setStatus('浏览器未能启用通知，请检查网站权限。站内通知仍会保留。')
    } finally {
      setAccess(permission())
      setOn(enabled())
      setBusy(false)
    }
  }
  return (
    <section className="desk-alerts" aria-label="桌面通知">
      <h2>桌面通知</h2>
      <p className="small">
        保留本项目标签页，即使切到其他窗口，也可收到行情、计划和后台研究提醒。桌面仅显示消息类型，不显示研究正文。
      </p>
      {access === 'unavailable' ? (
        <p className="small">当前浏览器不支持桌面通知，消息仍会进入通知中心。</p>
      ) : access === 'denied' ? (
        <p className="small">浏览器已阻止通知。请在网站设置中允许通知，再返回此页。</p>
      ) : (
        <div className="inline-links">
          <button type="button" className="outline" disabled={busy} onClick={() => change(false)}>
            {on ? '关闭桌面通知' : '开启桌面通知'}
          </button>
          {on && (
            <button type="button" className="text-link" disabled={busy} onClick={() => change(true)}>
              发送测试通知
            </button>
          )}
        </div>
      )}
      {status && (
        <p role="status" className="small">
          {status}
        </p>
      )}
    </section>
  )
}
