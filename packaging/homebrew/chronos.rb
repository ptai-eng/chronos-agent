class Chronos < Formula
  desc "Single-binary Rust MCP server & CLI for 5D Code Graph, AST editing, and blast-radius gating"
  homepage "https://github.com/ptai-eng/chronos-agent"
  version "1.8.2"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/ptai-eng/chronos-agent/releases/download/v#{version}/chronos-macos-arm64.tar.gz"
      sha256 "c48a2236bf4331c41fd4fa8b80405811efa8d4d973d9ad2f23aef1e77a3ade63"
    end
  end

  on_linux do
    if Hardware::CPU.intel?
      url "https://github.com/ptai-eng/chronos-agent/releases/download/v#{version}/chronos-linux-x64.tar.gz"
      sha256 "4cd17ab498e47f1fe4967ded1be75133755b1b51daa76422d254a889d40730ad"
    end
  end

  def install
    bin.install "chronos"
    bin.install "chronos-mcp"
  end

  test do
    assert_match "CHRONOS", shell_output("#{bin}/chronos --help")
    assert_match "CHRONOS", shell_output("#{bin}/chronos-mcp --help")
  end
end
