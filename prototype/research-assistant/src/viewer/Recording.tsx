import { useEffect, useRef, useState } from 'react'
import { apiUrl } from '../deskApi'
import { recordingTranscript, startTranscript, type Transcript } from '../deskStore'
import type { Original } from '../types'
import { useDesk } from '../useDesk'
import './recording.css'

function time(at: number) {
  return Math.floor(at / 60) + ':' + String(Math.floor(at % 60)).padStart(2, '0')
}

export function Recording({ file, url, source }: { file: Original; url: string; source?: string }) {
  const { selectRefs } = useDesk()
  const player = useRef<HTMLMediaElement | null>(null)
  const [broken, setBroken] = useState(false)
  const [result, show] = useState<Transcript>()
  const [refresh, reload] = useState(0)
  const [error, fail] = useState('')
  const [confirming, confirm] = useState(false)
  const [sending, send] = useState(false)
  const [timed, captions] = useState(false)

  useEffect(() => {
    const ac = new AbortController()
    let timer: ReturnType<typeof setTimeout>
    async function check() {
      try {
        const data = await recordingTranscript(file.id, ac.signal)
        if (ac.signal.aborted) return
        show(data)
        if (data.status === 'queued' || data.status === 'running') timer = setTimeout(check, 1800)
      } catch (e) {
        if (!ac.signal.aborted) fail((e as Error).message)
      }
    }
    fail('')
    void check()
    return () => {
      ac.abort()
      clearTimeout(timer)
    }
  }, [file.id, refresh])

  async function submit() {
    if (!result || sending || !confirming) return
    send(true)
    confirm(false)
    try {
      show(await startTranscript(result))
      reload((n) => n + 1)
    } catch (e) {
      fail('未能确认提交结果，请刷新状态。' + (e as Error).message)
    } finally {
      send(false)
    }
  }

  const media = {
    src: url,
    ref: (element: HTMLMediaElement | null) => {
      player.current = element
    },
    onError: () => setBroken(true),
    controls: true,
  }
  const ready = result?.status === 'ready' && !!result.content.trim()
  const download = (format: string) =>
    apiUrl(
      '/api/materials/' +
        encodeURIComponent(result!.materialId) +
        '/versions/' +
        result!.version +
        '/asr/content?format=' +
        format,
    )
  return (
    <div className="desk-recording">
      {broken ? (
        <p>浏览器无法播放此格式，仍可查看转写稿或下载原件。</p>
      ) : /\.(mp4|webm)$/i.test(file.name) ? (
        <video {...media} />
      ) : (
        <audio {...media} />
      )}
      <section aria-label="语音转写">
        <h3>语音转写 {result && <small>原件 v{result.version}</small>}</h3>
        {error ? (
          <div role="alert">
            <p>{error}</p>
            <button className="plain" onClick={() => reload((n) => n + 1)}>
              刷新状态
            </button>
          </div>
        ) : !result || sending ? (
          <p role="status">{sending ? '正在提交转写…' : '正在检查转写服务…'}</p>
        ) : result.status === 'disabled' ? (
          <p>
            转写服务未启用。请在服务端设置 PE_ASR_ENABLED=1 和 PE_ASR_API_BASE，按需配置
            PE_ASR_API_KEY，重启服务后再打开原件。也可以直接上传文字稿。
          </p>
        ) : result.status === 'queued' || result.status === 'running' ? (
          <p role="status">
            {result.status === 'queued' ? '转写排队中' : '正在转写'}
            ，完成后会自动显示。可以先关闭原件。
          </p>
        ) : ready ? (
          <>
            <p>机器转写可能有误，请对照原件核实。提问时仅发送转写文字和文件名。</p>
            <div className="recording-tools">
              {source && (
                <button className="primary" onClick={() => selectRefs([source])}>
                  用转写稿提问
                </button>
              )}
              <a className="text-link" href={download('txt')} download>
                下载文字稿
              </a>
              {result.srt && (
                <>
                  <a className="text-link" href={download('srt')} download>
                    下载字幕
                  </a>
                  <button className="text-link" onClick={() => captions(!timed)}>
                    {timed ? '查看全文' : '按时间查看'}
                  </button>
                </>
              )}
            </div>
            {timed ? (
              result.segments.map(
                (line, i) =>
                  typeof line?.text === 'string' &&
                  Number.isFinite(line.start) && (
                    <p key={i} className="recording-line">
                      <button
                        className="text-link"
                        disabled={broken}
                        onClick={() => {
                          if (player.current) player.current.currentTime = Math.max(0, line.start)
                        }}
                      >
                        {time(line.start)}
                      </button>
                      {line.text}
                    </p>
                  ),
              )
            ) : (
              <pre>{result.content}</pre>
            )}
          </>
        ) : result.status === 'ready' ? (
          <p>本次转写未识别出文字，请核对原件或上传文字稿。</p>
        ) : confirming ? (
          <>
            <p>
              将把「{file.name}」原件 v{result.version}{' '}
              的完整文件发送给服务端配置的转写服务，可能涉及外部联网和费用。请确认有权发送。
            </p>
            <div className="recording-tools">
              <button className="plain" onClick={() => confirm(false)}>
                取消转写
              </button>
              <button className="primary" onClick={submit}>
                确认发送并转写
              </button>
            </div>
          </>
        ) : (
          <>
            {result.status === 'failed' && <p role="alert">转写失败。{result.error}</p>}
            <p>转写服务已配置。仅在你确认后发送原件，完成后可用文字稿提问。</p>
            <button className="plain" onClick={() => confirm(true)}>
              {result.status === 'failed' ? '重试转写' : '开始转写'}
            </button>
          </>
        )}
      </section>
    </div>
  )
}
