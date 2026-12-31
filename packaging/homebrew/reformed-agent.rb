class ReformedAgent < Formula
  desc "Reformed Agent autonomous AI agent"
  homepage "https://github.com/yungSNAT/reformed-agent"
  version "1.0.0"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v1.0.0/reformed-agent-macos-aarch64.tar.gz"
      sha256 "58af85e0134a25c7d1a8169ca07337aad7a0b27b3ce30904435e0e89d44339c0"
    else
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v1.0.0/reformed-agent-macos-x86_64.tar.gz"
      sha256 "f24adf4c805f177b0893bdba6bc90663208eab4b18a94a159683a559a0836782"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v1.0.0/reformed-agent-linux-aarch64.tar.gz"
      sha256 "d8ff6fba839d24834287883609567202ef6f5309046da05cf4088c79ad3109fb"
    else
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v1.0.0/reformed-agent-linux-x86_64.tar.gz"
      sha256 "2b38771868612f5bfe4f5ebf3c885903e4883a4a1ecf4ef843570e8cd7732559"
    end
  end

  def install
    bin.install "reformed"
  end

  test do
    system "#{bin}/reformed", "--version"
  end
end
