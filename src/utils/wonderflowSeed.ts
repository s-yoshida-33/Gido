// src/utils/wonderflowSeed.ts
// WEB連携コンテンツの記事再開位置を、同じSTB上のWonderFlowに合わせる。
// WonderFlowが保存している「前回最後に表示した記事」をRust側(wonderflow_webfeed_seed)で取得し、
// iframeのURLに`#wfseed=`として付ける。iframe内ではRust側で全フレームに登録したブリッジが
// これを`window.wonderFlow.getState`としてテンプレートへ渡す。
// 取得できない場合は元のURLのまま返し、テンプレートは従来どおりlocalStorageから再開する。

import { invoke } from '@tauri-apps/api/core';
import { TIMELINE_API_URL } from '../config';
import { logDebug } from '../logs/logging';

export async function appendWonderFlowSeed(
  src: string,
  mediaId: string,
  which: 'next' | 'current',
): Promise<string> {
  try {
    const seed = await invoke<string | null>('wonderflow_webfeed_seed', {
      timelineUrl: TIMELINE_API_URL,
      mediaId,
      which,
    });
    if (!seed) {
      logDebug('WEBFEED', 'WonderFlowの再開位置が無いため従来どおり読み込む', { mediaId, which });
      return src;
    }
    logDebug('WEBFEED', 'WonderFlowの再開位置を引き継いでWEB連携コンテンツを読み込む', { mediaId, which });
    return `${src}#wfseed=${seed}`;
  } catch (err) {
    logDebug('WEBFEED', 'WonderFlowの再開位置の取得に失敗したため従来どおり読み込む', {
      mediaId,
      which,
      error: err instanceof Error ? err.message : String(err),
    });
    return src;
  }
}
