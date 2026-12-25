/** `contentTypes.ts` of Aether. */
export const CONTENT_TYPES = [
  'movie', 'show', 'documentary', 'news', 'kids', 'spot', 'promo', 'jingle', 'telemarketing',
] as const
export type ContentType = (typeof CONTENT_TYPES)[number]
