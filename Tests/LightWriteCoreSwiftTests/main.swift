// White-box tests of the frozen Swift core (LightWriteCoreSwift): its piece table and byte buffer internals.
import Foundation

setvbuf(stdout, nil, _IONBF, 0)

bufferTests()

print("\n\(TestContext.checks) checks, \(TestContext.failures) failures")
exit(TestContext.failures == 0 ? 0 : 1)
