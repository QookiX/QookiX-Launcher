export default {
  wish: {
    // ---- Header ----
    title: "Custom Modpack",
    newWorkspace: "New",
    historyBtn: "History ({n})",

    // ---- Form ----
    formHint:
      "Describe who you play with, what gameplay you want and your PC specs. The server will compose an installable list.",
    loginRequired: "Requires a QookiX account",
    promptPlaceholder:
      "e.g. Playing with two friends, want Create and some magic mods, average PC, not too large",
    version: "Version",
    loader: "Loader",
    generate: "Generate",
    generating: "Generating…",
    useCustomApi: "Generate with custom API",
    reuseCustomApi: "Reuses",
    translateSettingsLink: "Translation & AI models → Custom API",
    useCustomHintPrefix: "To generate with a custom API, go to",
    settingsLink: "Settings → Translation & AI models",
    useCustomHintSuffix:
      "switch the service to \"Custom API (OpenAI-compatible)\", then fill in the base URL, key and model",
    autoBaseMods: "Auto-include base mods",
    tierNone: "Do not include",
    tierBasic: "Basic: recipe viewer + performance",
    tierTools: "Basic + common utilities",
    tierAll: "All (incl. shaders/privacy)",

    // ---- Quota ----
    quotaDefault: "50 generations per calendar day.",
    quotaUnlimited: "{n} generated today (your account has no limit).",
    quotaLeft: "{left} / {limit} left today.",

    // ---- Result ----
    resultMeta: "{mods} mods · ~{ram}GB RAM · {mb}MB download",
    keywords: "Keywords: {list}",
    install: "Create instance and install ({n})",
    cancelInstall: "Cancel install",
    refinePlaceholderLocal: "Multi-round edits are unavailable in local mode",
    refinePlaceholder: "Keep refining, e.g. add a minimap mod, remove all magic mods",
    refining: "Updating…",
    refine: "Refine",
    autoFixHintLocal:
      "No auto-fix in local mode: crash diagnosis needs the server, which conflicts with \"local only\"",
    autoFixHint:
      "Launch after install and check for crashes; on failure the AI removes/adds mods and relaunches (an anonymized crash excerpt is uploaded)",
    autoCheckLog: "Auto-check log",
    continueFix: "Continue auto-fix",
    openInstance: "Open instance",
    continueFixDivider: "—— continue auto-fix ——",

    // ---- Mod groups ----
    groupCore: "Core gameplay",
    groupAddon: "Gameplay addons",
    groupTheme: "Themed mods",
    groupUtil: "Utilities",
    groupInfra: "Recipe viewer",
    groupOptimize: "Performance",
    groupDep: "Required dependencies",

    // ---- Chat panel ----
    assistant: "Modpack assistant",
    clearChatTitle: "Clear this conversation (history is kept)",
    clear: "Clear",
    collapseChat: "Collapse chat panel",
    clarifyEnabled: "Confirm requirements before generating",
    atMost: "at most",
    timesUnit: "times",
    chatEmptyWithPack:
      "Try asking: will this pack run out of memory? Why is this mod included? What does this launch error mean?",
    chatEmptyNoPack:
      "e.g. A relaxed tech survival for one player, must include Create, plus some storage and automation; no magic or shaders; 16GB older laptop, keep it under 25 mods.",
    thinking: "Thinking…",
    useDefault: "Continue with defaults",
    freeReplyHint: "You can also just type a reply below",
    chatPlaceholderLocal: "Chat is unavailable in local mode",
    chatPlaceholderAsk: "Type your answer…",
    chatPlaceholderWithPack: "Ask something…",
    chatPlaceholderNoPack: "Describe the modpack you want…",
    send: "Send",
    reopenChat: "AI assistant ‹",

    // ---- History dialog ----
    historyTitle: "Generation history",
    historyHint: "Stored locally. Click \"Restore\" to bring back the list and conversation.",
    clearAllConfirm: "Click again to confirm",
    clearAll: "Clear all",
    historyEmpty: "No history yet.",
    historyMeta: "{mc} / {loader} · {mods} mods · {msgs} messages",
    restore: "Restore",
    delete: "Delete",

    // ---- Generate / refine ----
    prunedMods: "Removed {n} mods with no build for {mc} / {loader}: {list}",
    genDone: "List generated, shown on the left.\n\nSteps:\n{trace}\n\n{n} mods in total.",
    genFailed: "Generation failed: {msg}",
    unknownError: "Unknown error",
    clarifyOption1: "Light and stable",
    clarifyOption2: "Content-rich",
    clarifyOption3: "Balanced",
    clarifyConfirm: "Quick check: {q}",
    clarifyFailed: "Clarification failed: {msg}",
    refineDone: "List updated as requested.\n\n{reply}",
    refineDoneNoReply: "List updated.",
    chatOnlyAssistant:
      "I'm a Q&A assistant and won't edit the list directly. Say \"add/remove a mod\" and I'll apply the change.",
    errorPrefix: "Error: {msg}",

    // ---- Version check ----
    versionMissingItem: "⚠ {by} requires {mod} {req}, currently {have}; not in the list, handle manually",
    versionNoMatch: "⚠ {by} requires {mod} {req}, but no version satisfies the range (currently {have})",
    versionUpgrade: "↑ {mod} {have} → {next} ({by} requires {req})",
    versionCheckFailed: "Version check failed: {msg}",

    // ---- Dependency install ----
    depLoaderVersion: "Dependency {name}: this is a loader version requirement, update NeoForge itself; skipped",
    depEcoConflict: "Dependency {name}: conflicts with the {loader} ecosystem or should not be auto-installed; skipped",
    depNotFound: "Dependency {name}: no matching project found; skipped",
    depNoVersion: "Dependency {name}: no build for {mc} / {loader}; skipped",
    depLatest: "Dependency {name}: already the latest version {ver}",
    depUpgraded: "Upgraded dependency {name}: {from} → {to}",
    depAdded: "Added dependency: {name}",
    depInstallFailed: "Dependency {name}: auto-install failed, please install manually",
    depRemovedWithParent:
      "Removed: {name} (its required dependency {deps} does not exist for this version)",
    depReason: "Required dependency of \"{name}\"",

    // ---- Crash fixing ----
    analyzingCrash: "Analyzing crash",
    launchExitAbnormal: "Game exited abnormally (code {code})",
    crashDetected: "Crash detected",
    launchFailed: "Launch failed: {msg}",
    launchCrashTitle: "Launch crash",
    fixAnalyzed: "Analysis ({strategy}): {text}",
    fixNoExplanation: "no explanation",
    fixSuggestAdd: "AI suggests adding dependencies: {list}",
    fixAddedDeps: "Installed {n} dependencies, relaunching to verify",
    fixAddDepsFailed: "Could not install the dependency, removing the mods that need it",
    fixRemovedDeps: "Removed {n} mods that needed the missing dependency, relaunching to verify",
    fixNoDependents: "No mod depends on that dependency either; please check manually",
    fixNothingDone: "Nothing was removed; check the chat on the right or the log",
    fixTooManyRemoved: "3 mods removed and still broken; stopping auto-removal, please check manually",
    fixSkipRequired: "Skipped required mod: {name}",
    fixRemoved: "Removed: {name}",
    fixNoSafeRemoval: "No mod can be safely removed; stopping auto-fix",
    fixFailed: "Fix failed: {msg}",
    jpmsSwapped: "JPMS conflict: replaced beta {name} with release {ver}",
    jpmsRemoved: "JPMS conflict: removed beta {name}, no release version available",
    jpmsFailed: "JPMS conflict: failed to handle {name}: {msg}",
    jpmsNoSafe: "JPMS conflict: detected, but no beta mod could be safely replaced; nothing changed",

    // ---- Launch check ----
    checkRound: "Launch check #{n}",
    checkLaunching: "▶ Launch #{n}, waiting up to 90s…",
    launchOk: "Launched normally",
    launchOkLog: "✓ Game launched normally, auto-check finished",
    noErrorCaptured: "    (no specific error captured; check the log on the instance page)",
    maxRounds:
      "Still broken after {n} auto-fix rounds; stopping to avoid wasting resources. Ask the AI in the chat, or click \"Refine\" to adjust the list",
    fixDone: "Fix applied, relaunching…",

    // ---- Install flow ----
    creatingInstance: "Creating instance…",
    defaultPackName: "Custom Modpack",
    ramAllocated: "Allocated {mb} MB of memory",
    installingGame: "Installing game files…",
    gameInstallFailed: "Game install failed: {msg}",
    gameInstallFailedHint:
      "{msg}. Check your network or download mirror and retry (the instance was created; you can delete it).",
    stoppedNoGame: "Stopped: game files are incomplete, installing mods and launching would fail",
    gameInstallStopped: "Game install failed, stopped",
    cancelledAfterGame: "Cancelled: game files handled, skipping mod install",
    checkingDeps: "Checking required dependencies…",
    depCheckFailed: "Dependency check: {msg}",
    cancelled: "Cancelled",
    installingOne: "Installing {n}/{total}: {name}",
    noCompatibleVersion: "No build for {mc} / {loader} ({n} candidates, none matched)",
    processed: "Processed {n}/{total}",
    cancelSummary: "Cancelled, installed {n}/{total}",
    failSummary: "Done, {n} failed",
    allInstalled: "All installed",
    criticalMissing:
      "Critical mods failed to install: {list}. Not launching — the game will crash without them. Retry or pick another version.",
    criticalMissingStopped: "Critical mods failed to install, stopped",
    tooManyFailed:
      "{n}/{total} mods failed to install; possibly a network or mirror issue. Not launching, check your network and retry.",
    tooManyFailedStopped: "Too many failures, stopped",
    checkingVersions: "Checking mod version compatibility…",
    cancelling: "Cancelling…",

    // ---- Chat quick-command replies ----
    cancelSent: "Cancel request sent.",
    openingInstance: "Opening instance details…",
    fixStarted: "Continuing auto-fix; the log keeps updating on the left.",
    fixRunning: "Auto-fix in progress, please wait.",
    installStarted: "Creating the instance and installing; progress is shown on the left.",
    workspaceReset: "Started a blank workspace.",
    historyOpened: "History opened.",
    autoFixOff: "Post-install auto-check disabled.",
    autoFixOn: "Post-install auto-check enabled.",
  },
};
