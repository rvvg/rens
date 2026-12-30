cask "rens" do
  version "0.2.4"
  sha256 "ee2ba7cd0e0c9386e0dc4fe9881c3fd62ab2dcb639a5caf920ba98f778bf2332"

  url "https://github.com/rvvg/rens/releases/download/v#{version}/Rens-#{version}-macos-arm64.dmg"
  name "Rens"
  desc "Desktop client for managing Kubernetes clusters"
  homepage "https://github.com/rvvg/rens"

  depends_on arch: :arm64
  depends_on :macos

  app "Rens.app"

  zap launchctl: "dev.rens.app",
      trash:     [
        "~/Library/Application Support/Rens",
        "~/Library/LaunchAgents/dev.rens.app.plist",
        "~/Library/Preferences/dev.rens.app.plist",
      ]
end
