# Written by ThoughtWorks for test runs. Loaded first in every Ruby the run starts
# (RUBYLIB=<this directory>, RUBYOPT=-rthoughtworks_test_hook).
#
# Registers the test reporter once a test framework is loaded. Minitest 5 would find a plugin on
# its own, Minitest 6 does not load plugins any more, so both are registered the same way.
if ENV["THOUGHTWORKS_TEST_REPORT"]
  module OpenIdeaTestHook
    @registered = false

    def self.register
      return if @registered
      return unless defined?(::Minitest) && ::Minitest.respond_to?(:extensions) && defined?(::Minitest::AbstractReporter)

      @registered = true
      require "thoughtworks/minitest_reporter"
      ::Minitest.extensions << "thoughtworks" unless ::Minitest.extensions.include?("thoughtworks")
    rescue StandardError, LoadError
      nil # reporting must never break a test run
    end

    # `require "minitest/autorun"` loads Minitest through require_relative, so look after every require.
    module Watch
      def require(path)
        result = super
        OpenIdeaTestHook.register
        result
      end
    end
  end

  Kernel.prepend(OpenIdeaTestHook::Watch)
end
