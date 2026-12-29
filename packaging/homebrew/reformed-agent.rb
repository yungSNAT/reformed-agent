class ReformedAgent < Formula
  desc "Reformed Agent autonomous AI agent"
  homepage "https://github.com/yungSNAT/reformed-agent"
  version "0.25.10"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v0.25.10/reformed-agent-macos-aarch64.tar.gz"
      sha256 "a8462aa54dec2124d1ce8b8120969fe71dffcc677180e53468d9c7fdbe48496e"
    else
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v0.25.10/reformed-agent-macos-x86_64.tar.gz"
      sha256 "d4b3bed22516669522d7c61e2594806e2bcbac55ed506660da380b6b39265fcc"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v0.25.10/reformed-agent-linux-aarch64.tar.gz"
      sha256 "f754cd8f0e0ee14562c5080efe446c630c3417678b1ef56e5130c43d32411627"
    else
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v0.25.10/reformed-agent-linux-x86_64.tar.gz"
      sha256 "c2f874b3bfff8c444c604e8dd7e4285cfe5a02d9096365222314f0041a3252f3"
    end
  end

  def install
    bin.install "reformed"
  end

  test do
    system "#{bin}/reformed", "--version"
  end
end
