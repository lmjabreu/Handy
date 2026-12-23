import React, { useEffect, useState } from "react";
import { emit, listen } from "@tauri-apps/api/event";

/**
 * Upstream's version, when it's newer than the one this build is based on.
 * Clicking starts the Claude session that prepares our build of it
 * (update_notices.rs). Only for whoever maintains this build, so the text
 * isn't translated.
 */
const UpstreamUpdate: React.FC = () => {
  const [version, setVersion] = useState<string | null>(null);

  useEffect(() => {
    const unlisten = listen<string | null>("upstream-update", (event) =>
      setVersion(event.payload),
    );
    unlisten.then(() => emit("upstream-update-request"));
    return () => {
      unlisten.then((stop) => stop());
    };
  }, []);

  if (!version) return null;
  return (
    <>
      <span>•</span>
      <button
        onClick={() => emit("upstream-update-open")}
        title="Start a Claude session that prepares our build of it"
        className="text-logo-primary font-medium transition-colors"
      >
        {/* eslint-disable-next-line i18next/no-literal-string */}
        <span>Upstream v{version} is out</span>
      </button>
    </>
  );
};

export default UpstreamUpdate;
