(() => {
  // Theme switcher (Light / Dark with persisted preference & OS fallback)
  const root = document.documentElement;
  const themeBtn = document.getElementById("theme-toggle");
  const themeLabel = document.getElementById("theme-label");
  const colorSchemeQuery = window.matchMedia("(prefers-color-scheme: dark)");

  function applyTheme(theme) {
    root.dataset.theme = theme;
    const isDark = theme === "dark";
    if (themeBtn) {
      themeBtn.setAttribute("aria-pressed", String(isDark));
    }
    if (themeLabel) {
      themeLabel.textContent = isDark ? "Light" : "Dark";
    }
  }

  const initialTheme =
    root.dataset.theme === "dark" || root.dataset.theme === "light"
      ? root.dataset.theme
      : colorSchemeQuery.matches
      ? "dark"
      : "light";
  applyTheme(initialTheme);

  themeBtn?.addEventListener("click", () => {
    const next = root.dataset.theme === "dark" ? "light" : "dark";
    applyTheme(next);
    try {
      localStorage.setItem("wispr-theme", next);
    } catch {
      // ignore storage failure in private browsing
    }
  });

  colorSchemeQuery.addEventListener("change", (event) => {
    try {
      if (localStorage.getItem("wispr-theme")) return;
    } catch {
      // ignore
    }
    applyTheme(event.matches ? "dark" : "light");
  });

  // Interactive hero floating pill demo
  const pill = document.getElementById("demo-pill");
  const toggleBtn = document.getElementById("demo-toggle-btn");
  const cancelBtn = document.getElementById("demo-cancel-btn");
  const liveBubble = document.getElementById("demo-live-bubble");
  const liveWords = document.getElementById("demo-words");
  const liveTimer = document.getElementById("demo-timer");
  const waveBars = Array.from(document.querySelectorAll("#demo-wave span"));
  const typedText = document.getElementById("editor-typed-text");

  const sampleSentences = [
    ["Ship", "the", "Rust", "overlay", "build", "and", "keep", "background", "RAM", "tiny."],
    ["Start", "meeting", "notes", "with", "both", "mic", "and", "system", "audio", "enabled."],
    ["Connect", "Claude", "or", "Gemini", "over", "stdio", "using", "flowrust", "mcp."],
  ];

  let active = false;
  let sentenceIdx = 0;
  let timers = [];
  let waveRaf = null;

  function clearDemoTimers() {
    for (const id of timers) clearTimeout(id);
    timers = [];
    if (waveRaf !== null) {
      cancelAnimationFrame(waveRaf);
      waveRaf = null;
    }
  }

  function animateWave() {
    if (!active) return;
    const now = performance.now() * 0.009;
    waveBars.forEach((bar, i) => {
      const bell = 1 - Math.abs((i / (waveBars.length - 1)) * 2 - 1) * 0.68;
      const energy = 0.45 + 0.55 * Math.abs(Math.sin(now + i * 0.7));
      bar.style.height = `${(4 + energy * 14 * bell).toFixed(1)}px`;
      bar.style.backgroundColor = energy > 0.72 ? "#6fe3ff" : "#dce5f7";
    });
    waveRaf = requestAnimationFrame(animateWave);
  }

  function stopToToast(cancelled = false) {
    clearDemoTimers();
    active = false;
    toggleBtn.textContent = "Simulate dictation";

    if (cancelled) {
      pill.dataset.phase = "idle";
      liveBubble.dataset.state = "hidden";
      return;
    }

    const words = sampleSentences[sentenceIdx];
    sentenceIdx = (sentenceIdx + 1) % sampleSentences.length;
    pill.dataset.phase = "toast";
    liveBubble.dataset.state = "toast";
    liveWords.textContent = `Pasted ${words.length} words`;
    typedText.textContent = words.join(" ");

    timers.push(
      setTimeout(() => {
        pill.dataset.phase = "idle";
        liveBubble.dataset.state = "hidden";
      }, 1400)
    );
  }

  function startDemo() {
    clearDemoTimers();
    active = true;
    toggleBtn.textContent = "Finish & paste";
    pill.dataset.phase = "listening";
    liveBubble.dataset.state = "listening";
    liveTimer.textContent = "0:00";
    liveWords.textContent = "Listening...";
    animateWave();

    const words = sampleSentences[sentenceIdx];
    const startMs = performance.now();

    const clockLoop = () => {
      if (!active) return;
      const secs = Math.floor((performance.now() - startMs) / 1000);
      liveTimer.textContent = `0:${String(secs).padStart(2, "0")}`;
      timers.push(setTimeout(clockLoop, 250));
    };
    timers.push(setTimeout(clockLoop, 250));

    words.forEach((word, idx) => {
      timers.push(
        setTimeout(() => {
          if (!active) return;
          if (idx === 0) liveWords.textContent = "";
          if (idx > 0) liveWords.appendChild(document.createTextNode(" "));
          const span = document.createElement("span");
          span.className = "word-fresh";
          span.textContent = word;
          liveWords.appendChild(span);
        }, 320 + idx * 145)
      );
    });

    timers.push(setTimeout(() => stopToToast(false), 320 + words.length * 145 + 480));
  }

  function toggleDemo() {
    if (active) {
      stopToToast(false);
    } else {
      startDemo();
    }
  }

  pill?.addEventListener("click", toggleDemo);
  toggleBtn?.addEventListener("click", toggleDemo);
  cancelBtn?.addEventListener("click", (e) => {
    e.stopPropagation();
    stopToToast(true);
  });

  // Workflow tabs
  const tabBtns = document.querySelectorAll(".tab-btn");
  const tabPanels = document.querySelectorAll(".tab-panel");
  tabBtns.forEach((btn) => {
    btn.addEventListener("click", () => {
      const target = btn.dataset.tab;
      tabBtns.forEach((b) => {
        const isSel = b === btn;
        b.classList.toggle("is-active", isSel);
        b.setAttribute("aria-selected", String(isSel));
      });
      tabPanels.forEach((panel) => {
        panel.classList.toggle("is-active", panel.dataset.panel === target);
      });
    });
  });

  // Copy buttons
  document.querySelectorAll(".copy-btn").forEach((btn) => {
    btn.addEventListener("click", async () => {
      const raw = btn.dataset.copy || "";
      try {
        await navigator.clipboard.writeText(raw);
        const prev = btn.textContent;
        btn.textContent = "Copied";
        setTimeout(() => {
          btn.textContent = prev;
        }, 1200);
      } catch {
        btn.textContent = "Copy manually";
      }
    });
  });

  // OS detection highlight
  const ua = navigator.userAgent.toLowerCase();
  const noteEl = document.getElementById("detected-platform-note");
  const primaryBtn = document.getElementById("primary-download-btn");
  const winPane = document.getElementById("pane-windows");
  const ubuntuPane = document.getElementById("pane-ubuntu");
  const macPane = document.getElementById("pane-macos");

  if (ua.includes("mac os") || ua.includes("macintosh")) {
    macPane?.classList.add("is-highlighted");
    if (primaryBtn) {
      primaryBtn.textContent = "Download for macOS";
      primaryBtn.href = "#pane-macos";
    }
    if (noteEl) {
      noteEl.textContent = "Detected macOS — Universal, Apple Silicon (aarch64), and Intel builds available.";
    }
  } else if (ua.includes("linux")) {
    ubuntuPane?.classList.add("is-highlighted");
    if (primaryBtn) {
      primaryBtn.textContent = "Download Ubuntu .deb";
      primaryBtn.href = "#pane-ubuntu";
    }
    if (noteEl) {
      noteEl.textContent = "Detected Linux — jump straight to the Ubuntu .deb or portable .tar.gz below.";
    }
  } else if (ua.includes("win")) {
    winPane?.classList.add("is-highlighted");
    if (primaryBtn) {
      primaryBtn.textContent = "Download for Windows";
      primaryBtn.href = "#pane-windows";
    }
    if (noteEl) {
      noteEl.textContent = "Detected Windows — single flowrust.exe binary with system tray and automatic startup.";
    }
  }
})();
