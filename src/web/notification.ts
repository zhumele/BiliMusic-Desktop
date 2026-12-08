// 浏览器 / fnOS 模式下的 @tauri-apps/plugin-notification 替身。
//
// 飞牛桌面以 http://<NAS_IP>:8899 打开应用，属于非安全上下文，浏览器 Notification
// API 在多数浏览器里不可用；系统通知也无法越过浏览器权限模型。这里统一返回
// 「未授权 / 不支持」，让界面显示与 HarmonyOS 一致的能力提示，而不是静默成功。
// src/services/systemNotifications.ts 会把 unsupported 映射为界面上的禁用态。

export type Options = {
  title: string
  body?: string
  icon?: string
  sound?: string
  attachment?: string
  largeBody?: string
  summary?: string
  actionTypeId?: string
  group?: string
  groupSummary?: boolean
  inboxLines?: string[]
  extra?: Record<string, unknown>
  id?: number
  channelId?: string
  schedule?: unknown
  autoCancel?: boolean
  silent?: boolean
}

export async function isPermissionGranted(): Promise<boolean> {
  return false
}

export async function requestPermission(): Promise<'granted' | 'denied' | 'default'> {
  return 'denied'
}

export function sendNotification(_options: Options | string): void {
  // 浏览器/飞牛模式下没有可用的系统通知通道，静默丢弃。
}

export async function cancel(_notifications: unknown): Promise<void> {
  /* noop */
}

export async function cancelAll(): Promise<void> {
  /* noop */
}

export async function createChannel(_channel: unknown): Promise<void> {
  /* noop */
}

export async function removeChannel(_id: string): Promise<void> {
  /* noop */
}

export async function channels(): Promise<unknown[]> {
  return []
}

export async function registerActionTypes(_types: unknown): Promise<void> {
  /* noop */
}

export async function pending(): Promise<unknown[]> {
  return []
}

export async function active(): Promise<unknown[]> {
  return []
}
