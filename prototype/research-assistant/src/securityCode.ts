export function securityCode(input: string) {
  const value = input.trim().replace(/\s+/g, '').toUpperCase()
  const m = /^(?:(SH|SZ|BJ|HK)\.?([0-9]+)|([0-9]+)\.?(SH|SZ|BJ|HK))$/.exec(value)
  if (m) {
    const exchange = m[1] || m[4]
    const digits = m[2] || m[3]
    if (exchange === 'HK' && digits.length <= 5) return digits.padStart(5, '0') + '.HK'
    if (exchange !== 'HK' && digits.length === 6) return digits + '.' + exchange
  }
  if (/^[A-Z]{1,10}\.US$/.test(value)) return value
  return ''
}
