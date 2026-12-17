export interface ShopDisplaySetting {
  genreMemoMaxItems?: number;
  /** ショップ名の末尾から非表示にする文字数（未設定・0: すべて表示） */
  nameHiddenChars?: number;
}

// Key is ShopId
export type ShopSettings = Record<string, ShopDisplaySetting>;

export const INITIAL_SHOP_SETTINGS: ShopSettings = {};

/**
 * ショップ名の末尾から指定文字数を除いた表示名を返す。
 * 文字数はサロゲートペア（絵文字など）も1文字として数える。
 * すべて消えてしまう場合は先頭1文字だけ残す。
 */
export function getDisplayShopName(name: string, hiddenChars?: number): string {
  if (!hiddenChars || hiddenChars <= 0) return name;
  const chars = Array.from(name);
  const keep = Math.max(1, chars.length - hiddenChars);
  return chars.slice(0, keep).join("");
}
