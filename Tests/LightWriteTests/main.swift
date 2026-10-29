import Foundation

setvbuf(stdout, nil, _IONBF, 0)

bufferTests()
ioTests()
featureTests()

print("\n\(TestContext.checks) checks, \(TestContext.failures) failures")
exit(TestContext.failures == 0 ? 0 : 1)
