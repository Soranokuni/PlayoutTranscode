import { expect, it } from 'vitest'
import { bytes, clock, exactClock, fileName, speed, plain, stage, toolVersion } from '../src/lib/format'
import { describeErrorCategory } from '../src/lib/errorCategories'
import { closeToast, toast, toasts } from '../src/lib/toast'

it('writes times, sizes and speeds as a person reads them', () => {
  expect(clock(3_723_000)).toBe('1:02:03')
  expect(clock(59_999)).toBe('0:59')
  expect(exactClock(61_040)).toBe('1:01.040')
  expect(bytes(1_500_000_000)).toBe('1,5 GB')
  expect(bytes(0)).toBe('0 B')
  expect(speed('3.21x')).toBe('3,2×')
  expect(speed('N/A')).toBe('')
  expect(fileName('\\\\nas\\a\\b.mov')).toBe('b.mov')
  expect(fileName('/mnt/a/b.mov')).toBe('b.mov')
})

it('says the stages it knows and leaves the others as they came', () => {
  expect(stage('Queued')).toBe('Στην ουρά')
  expect(stage('Retrying in 1500ms')).toBe('Ξαναδοκιμάζει σε 2″')
  expect(stage('Something new')).toBe('Something new')
})

it('never shows an empty reason for a failure', () => {
  expect(describeErrorCategory('io_disk_full').label).toBe('Γέμισε ο δίσκος')
  expect(describeErrorCategory('a_new_code')).toEqual({ label: 'a_new_code', hint: '', quarantined: false })
  expect(describeErrorCategory(undefined).label).toBe('Απέτυχε')
  expect(describeErrorCategory('constructor').label).toBe('constructor')
})

it('keeps at most four messages, the newest', () => {
  for (let i = 0; i < 6; i++) toast('info', String(i))
  expect(toasts.value.map((x) => x.title)).toEqual(['2', '3', '4', '5'])
  toasts.value.forEach((x) => closeToast(x.id))
  expect(toasts.value).toEqual([])
})

it('searches without accents, capitals or the last sigma', () => {
  expect(plain('ΑΠΌΣΠΑΣΜΑ Φάρος')).toBe(plain('αποσπασμα φαροσ'))
})

it('does not take the version of ffmpeg from the end of the line', () => {
  expect(toolVersion('ffmpeg version 9.0.2-full Copyright (c) 2000-2026 the FFmpeg developers')).toBe('9.0.2-full')
  expect(toolVersion('something else')).toBe('something else')
  expect(toolVersion(null)).toBe('')
})
