class ReformedAgent < Formula
  desc "Reformed Agent autonomous AI agent"
  homepage "https://github.com/yungSNAT/reformed-agent"
  version "0.25.0"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v0.25.0/reformed-agent-macos-aarch64.tar.gz"
      sha256 "477ec30f4f895dba7fe62333a9318f22d01d9d596614ca2778f7a19aeb7399fe"
    else
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v0.25.0/reformed-agent-macos-x86_64.tar.gz"
      sha256 "e340db18dc324039027319bc7959641de9e30200eb7f9524b68d9dfa5decef53"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v0.25.0/reformed-agent-linux-aarch64.tar.gz"
      sha256 "b3bdfcbc2247e97f31579867ddc000d1706a7fd914c34bb6dd2f664f29ce250a"
    else
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v0.25.0/reformed-agent-linux-x86_64.tar.gz"
      sha256 "60d96a3a78533c47e7f06f3f2a43839da5423502315aa9ddba20b1a14c683e24"
    end
  end

  def install
    bin.install "reformed"
  end

  test do
    system "#{bin}/reformed", "--version"
  end
end
