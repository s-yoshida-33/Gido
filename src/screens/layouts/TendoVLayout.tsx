// src/screens/layouts/TendoVLayout.tsx
// Layout for 天童（縦） — same 縦長3列 layout as 堺北花田（縦）, with 天童's bundled
// vertical floor map and open-time image. S3-synced images take precedence when present.

import React from "react";

import SakaikitahanadaVLayout from "./SakaikitahanadaVLayout";
import type { LayoutProps } from "./types";

import floorMap1F from "../../assets/malls/tendo/floor-v-1F-map.webp";
import openTimeImage from "../../assets/malls/tendo/open-time.webp";

const FLOOR_MAPS: Record<string, string> = {
  "1F": floorMap1F,
};

const TendoVLayout: React.FC<LayoutProps> = (props) => (
  <SakaikitahanadaVLayout
    {...props}
    bundledFloorMaps={FLOOR_MAPS}
    bundledOpenTimeImage={openTimeImage}
  />
);

export default TendoVLayout;
