class ReformedAgent < Formula
  desc "Reformed Agent autonomous AI agent"
  homepage "https://github.com/yungSNAT/reformed-agent"
  version "0.25.11"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v0.25.11/reformed-agent-macos-aarch64.tar.gz"
      sha256 "658de78650978346385d08408b83bb71bf610fde149e0c4d4251b68e9e4b5b73"
    else
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v0.25.11/reformed-agent-macos-x86_64.tar.gz"
      sha256 "575f0d84d416bcc0c057c93f4e5d908f27194087900635639064a77473c54976"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v0.25.11/reformed-agent-linux-aarch64.tar.gz"
      sha256 "16b17d0d013fefcfbb1f8dea7b3a4e86730de7e4b1b5a5a35dbe583b9fd59f99"
    else
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v0.25.11/reformed-agent-linux-x86_64.tar.gz"
      sha256 "e68d57aa9f9700cbd41f29f9a71e96fb5197d8724913e38e334cb384e48f0026"
    end
  end

  def install
    bin.install "reformed"
  end

  test do
    system "#{bin}/reformed", "--version"
  end
end
