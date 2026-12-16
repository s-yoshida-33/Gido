// src/screens/layouts/TendoLayout.tsx
// Layout for 天童 mall — same "田の字型" layout as 堺北花田, with 天童's bundled floor maps.
// The open-time image is 堺北花田's bundled one for now (until 天童's is uploaded to S3).

import React from "react";

import SakaikitahanadaLayout from "./SakaikitahanadaLayout";
import type { LayoutProps } from "./types";

import floorMap1F from "../../assets/malls/tendo/floor-1F-map.webp";
import floorMap2F from "../../assets/malls/tendo/floor-2F-map.webp";

const FLOOR_MAPS: Record<string, string> = {
  "1F": floorMap1F,
  "2F": floorMap2F,
};

const TendoLayout: React.FC<LayoutProps> = (props) => (
  <SakaikitahanadaLayout {...props} bundledFloorMaps={FLOOR_MAPS} />
);

export default TendoLayout;
