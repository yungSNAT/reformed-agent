class ReformedAgent < Formula
  desc "Reformed Agent autonomous AI agent"
  homepage "https://github.com/yungSNAT/reformed-agent"
  version "0.24.0"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v0.24.0/reformed-agent-macos-aarch64.tar.gz"
      sha256 "b5739988548ab04d2b7fa95d1a2a3a1856f1141db41984281960316ce67db3c1"
    else
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v0.24.0/reformed-agent-macos-x86_64.tar.gz"
      sha256 "976c113b7f7c5cb4f457f08b55979a362964e3487d6fcd1d45925f8c30e28d36"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v0.24.0/reformed-agent-linux-aarch64.tar.gz"
      sha256 "33fc37d85f269d260d1edd8c1404e10672e01ea23acba0df38c02fe0cc9a3bfe"
    else
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v0.24.0/reformed-agent-linux-x86_64.tar.gz"
      sha256 "8257273a9b565ce8340a26c4eb1df23cabe79cbc8a0a53830a538710f158fec8"
    end
  end

  def install
    bin.install "reformed"
  end

  test do
    system "#{bin}/reformed", "--version"
  end
end
