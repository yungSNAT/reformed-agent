class ReformedAgent < Formula
  desc "Reformed Agent autonomous AI agent"
  homepage "https://github.com/yungSNAT/reformed-agent"
  version "0.25.2"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v0.25.2/reformed-agent-macos-aarch64.tar.gz"
      sha256 "e0b2ac808d3d3af1df1eb9a1f551685b63b5cbb8c5d948ed83b0499145eeb769"
    else
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v0.25.2/reformed-agent-macos-x86_64.tar.gz"
      sha256 "e5d3819a148d408305c6b1a0777f84f06b8a849e926bca6142aec9b5d4e8315a"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v0.25.2/reformed-agent-linux-aarch64.tar.gz"
      sha256 "e5ffcc362de137f9bf6677ffcde7d9cc9e7e10306de6a4e87474009168c57383"
    else
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v0.25.2/reformed-agent-linux-x86_64.tar.gz"
      sha256 "23d106f7dcbbd91924c2899c49e53196699ea963b4a1b1db4dcf7e8bc7ea3e5b"
    end
  end

  def install
    bin.install "reformed"
  end

  test do
    system "#{bin}/reformed", "--version"
  end
end
