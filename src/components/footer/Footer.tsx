import React, { useState, useEffect } from "react";
import { getVersion } from "@tauri-apps/api/app";

import ModelSelector from "../model-selector";
import UpdateChecker from "../update-checker";
import UpstreamUpdate from "../update-checker/UpstreamUpdate";
import NoticeChip from "./NoticeChip";
import TranscriptionStatus from "./TranscriptionStatus";

interface FooterProps {
  onShowHistory: () => void;
}

/** "0.10.3-island.202612231433" is too long to read here: "0.10.3 (23 Dec)". */
const shortVersion = (version: string) => {
  const build = version.match(/^([\d.]+)-island\.(\d{4})(\d\d)(\d\d)/);
  if (!build) return version;
  const [, base, year, month, day] = build;
  const date = new Date(Number(year), Number(month) - 1, Number(day));
  return `${base} (${date.toLocaleDateString(undefined, { day: "numeric", month: "short" })})`;
};

const Footer: React.FC<FooterProps> = ({ onShowHistory }) => {
  const [version, setVersion] = useState("");

  useEffect(() => {
    const fetchVersion = async () => {
      try {
        const appVersion = await getVersion();
        setVersion(appVersion);
      } catch (error) {
        console.error("Failed to get app version:", error);
        setVersion("0.1.2");
      }
    };

    fetchVersion();
  }, []);

  return (
    <div className="w-full border-t border-line pt-3">
      <div className="flex justify-between items-center text-xs px-4 pb-3 text-ink-2">
        <div className="flex items-center gap-4">
          <ModelSelector />
          <TranscriptionStatus onShowHistory={onShowHistory} />
        </div>

        <div className="flex items-center gap-3">
          {/* Update Status */}
          <div className="flex items-center gap-1">
            <UpdateChecker />
            <span>•</span>
            {/* eslint-disable-next-line i18next/no-literal-string */}
            <span title={`v${version}`}>v{shortVersion(version)}</span>
            <UpstreamUpdate />
          </div>
          <NoticeChip />
        </div>
      </div>
    </div>
  );
};

export default Footer;
