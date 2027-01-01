// Stands in for IOKit in the simulator, which has no backlight: what the library says is written down.
#import <Foundation/Foundation.h>
typedef unsigned int io_service_t;
#define kIOMainPortDefault 0
#define IOServiceMatching(name) (name)
#define IOServiceGetMatchingService(port, name) (!strcmp(name, "AppleARMBacklight"))
#define IOObjectRelease(service) ((void)(service))
#define IORegistryEntrySetCFProperties(service, words) look_heard((__bridge NSDictionary *)(words))
void look_heard(NSDictionary *words);
