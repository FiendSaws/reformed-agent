class ReformedAgent < Formula
  desc "Reformed Agent autonomous AI agent"
  homepage "https://github.com/yungSNAT/reformed-agent"
  version "0.25.1"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v0.25.1/reformed-agent-macos-aarch64.tar.gz"
      sha256 "7e4e6782b973598b04e85cbdd428f90e7749eaaca32bd126ef07f0bb6ea5ee8c"
    else
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v0.25.1/reformed-agent-macos-x86_64.tar.gz"
      sha256 "1eb492cc70c731a63719a0c783eb766d2a9d9767be8cd3a7c64744fb1cc9acd5"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v0.25.1/reformed-agent-linux-aarch64.tar.gz"
      sha256 "96cf939983d66a333e958d0cc028625504b95fa23955e30693b4a34da2ac3154"
    else
      url "https://github.com/yungSNAT/reformed-agent/releases/download/v0.25.1/reformed-agent-linux-x86_64.tar.gz"
      sha256 "75cac1819c8d82afe3acb6d60cc0d88d3b48ce50f7ee2ebffce41b940769a9b8"
    end
  end

  def install
    bin.install "reformed"
  end

  test do
    system "#{bin}/reformed", "--version"
  end
end
