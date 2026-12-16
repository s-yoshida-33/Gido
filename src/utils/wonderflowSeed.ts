// src/utils/wonderflowSeed.ts
// WEB連携コンテンツの記事再開位置を、同じSTB上のWonderFlowに合わせる。
// WonderFlowが保存している「前回最後に表示した記事」をRust側(wonderflow_webfeed_seed)で取得し、
// iframeのURLに`#wfseed=`として付ける。iframe内ではRust側で全フレームに登録したブリッジが
// これを`window.wonderFlow.getState`としてテンプレートへ渡す。
// 取得できない場合は元のURLのまま読み込み、テンプレートは従来どおりlocalStorageから再開する。

import { invoke } from '@tauri-apps/api/core';
import { TIMELINE_API_URL } from '../config';
import { logInfo } from '../logs/logging';

/**
 * WonderFlowの保存値(`#wfseed=`に付けるhex文字列)を取得する。取得できなければnull。
 * `which`は、対象アイテムがWonderFlowのタイムライン上で次(`is_next`)か現在(`is_current`)か。
 * 結果はINFOでログに残す(本番ビルドでも現地で確認できるように)。
 */
export async function fetchWonderFlowSeed(
  mediaId: string,
  which: 'next' | 'current',
): Promise<string | null> {
  try {
    const seed = await invoke<string>('wonderflow_webfeed_seed', {
      timelineUrl: TIMELINE_API_URL,
      mediaId,
      which,
    });
    logInfo('WEBFEED', 'WonderFlowの再開位置を取得', { mediaId, which });
    return seed;
  } catch (err) {
    logInfo('WEBFEED', 'WonderFlowの再開位置を取得できず', {
      mediaId,
      which,
      reason: typeof err === 'string' ? err : err instanceof Error ? err.message : String(err),
    });
    return null;
  }
}

/** URLに`#wfseed=`を付ける(seedがnullなら元のURLのまま)。 */
export function appendWonderFlowSeed(src: string, seed: string | null): string {
  return seed ? `${src}#wfseed=${seed}` : src;
}
